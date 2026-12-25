//! Gamescope `STEAM_GAME` / focus management, Steam overlay `PropertyNotify` watcher,
//! XWayland game window demotion, Steam window minimization, and stacking reclaim.

use std::ffi::{CStr, c_int, c_long, c_uint, c_ulong};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use super::ffi::{
    Atom, Display, IS_VIEWABLE, PROPERTY_CHANGE_MASK, PROPERTY_NOTIFY, Window, X, X11_HELPER_LOCK,
    XA_CARDINAL, XPropertyEvent, XWindowAttributes, ensure_nonfatal_x11_errors,
    read_cardinal_property, read_cardinal_property_raw, send_ewmh_client_message, window_has_atom,
    window_net_wm_pid,
};
use super::focus::{is_peer_xid, is_session_pid};
use super::lock;

/// Canonical Gamescope `STEAM_GAME` cardinal for Non-Steam shortcuts when no 32-bit
/// shortcut appid is present in the upper 32 bits of `SteamGameId`.
pub(super) const GAMESCOPE_NON_STEAM_GAME_ID: u32 = 769;

/// Decodes the 32-bit `STEAM_GAME` X11 cardinal from `SteamAppId` / `SteamGameId`.
/// Handles normal 32-bit Steam AppIDs as well as 64-bit `CGameID` values for Non-Steam
/// shortcuts (`type == 2`, where the 32-bit shortcut AppID sits in the upper 32 bits
/// rather than the low 32 bits `0x0200_0000`).
pub(super) fn gamescope_steam_game_id(
    steam_app_id: Option<&str>,
    steam_game_id: Option<&str>,
) -> Option<u32> {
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
        return Some(if high32 != 0 {
            high32
        } else {
            GAMESCOPE_NON_STEAM_GAME_ID
        });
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
pub(super) fn parse_host_pid(raw: Option<&str>) -> Option<u32> {
    raw.and_then(|s| s.trim().parse::<u32>().ok())
        .filter(|&p| p > 1)
}

/// Returns the `STEAM_GAME` X11 cardinal for PeerParty's launcher window under Gamescope:
/// `0` while a child session owns the display (demoting the still-mapped launcher behind
/// the compositor or solo game without unmapping it), or the cached / resolved app ID when
/// active.
pub(super) fn gamescope_app_steam_game_cardinal(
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

unsafe fn with_root_children<R>(
    x: &X,
    dpy: *mut Display,
    root_win: Window,
    f: impl FnOnce(&[Window]) -> R,
) -> Option<R> {
    let (Some(query_tree), Some(xfree)) = (x.query_tree, x.xfree) else {
        return None;
    };
    let mut root: Window = 0;
    let mut parent: Window = 0;
    let mut children: *mut Window = std::ptr::null_mut();
    let mut nchildren: c_uint = 0;
    // SAFETY: `dpy` is a valid X11 connection and out-pointers live for the call.
    let ok = unsafe {
        query_tree(
            dpy,
            root_win,
            &mut root,
            &mut parent,
            &mut children,
            &mut nchildren,
        )
    };
    if ok == 0 {
        return None;
    }
    let slice = if !children.is_null() && nchildren > 0 {
        // SAFETY: `XQueryTree` returned `nchildren` valid `Window` entries in `children`.
        unsafe { std::slice::from_raw_parts(children, nchildren as usize) }
    } else {
        &[]
    };
    let out = f(slice);
    if !children.is_null() {
        // SAFETY: `children` was allocated by `XQueryTree` and is freed once via `XFree`.
        unsafe { xfree(children.cast()) };
    }
    Some(out)
}

unsafe fn viewable_window_attrs(
    x: &X,
    dpy: *mut Display,
    win: Window,
) -> Option<XWindowAttributes> {
    // SAFETY: `XWindowAttributes` is plain-old-data and valid when zero-initialized.
    let mut attrs: XWindowAttributes = unsafe { std::mem::zeroed() };
    let ok = x.get_window_attributes.is_some_and(|f| {
        // SAFETY: Caller guarantees `dpy` is a valid X11 connection and `attrs` is writable.
        unsafe { f(dpy, win, &mut attrs) != 0 }
    });
    (ok && attrs.map_state == IS_VIEWABLE && attrs.width > 1 && attrs.height > 1).then_some(attrs)
}

fn with_default_x11_display(
    require_display_env: bool,
    f: impl FnOnce(&X, *mut Display, c_int, Window) -> usize,
) -> usize {
    if require_display_env && std::env::var_os("DISPLAY").is_none_or(|v| v.is_empty()) {
        return 0;
    }
    let _guard = lock(&X11_HELPER_LOCK);
    let Some(x) = X::get() else {
        return 0;
    };
    ensure_nonfatal_x11_errors(x);
    // SAFETY: Passing null connects to the default `DISPLAY`.
    let dpy = unsafe { (x.open)(std::ptr::null()) };
    if dpy.is_null() {
        return 0;
    }
    // SAFETY: `dpy` is a non-null X11 display connection.
    let screen = unsafe { (x.default_screen)(dpy) };
    // SAFETY: `dpy` and `screen` are valid for querying the root window.
    let root_win = unsafe { (x.root)(dpy, screen) };
    let out = f(x, dpy, screen, root_win);
    // SAFETY: `dpy` was opened in this function and is closed once.
    unsafe { (x.close)(dpy) };
    out
}

/// Updates `STEAM_GAME` and stacking/focus on every viewable normal top-level X11 window
/// owned by `target_pid` inside Gamescope. Used to yield focus from the launcher to a child
/// session without unmapping the launcher window (`active = false`), and to hand
/// `STEAM_GAME` + focus straight back to the launcher before the compositor closes or after
/// a solo game exits (`active = true`).
///
/// # Safety
/// `dpy` must be a valid open X11 `Display` connection returned by `x.open`, and `root_win`
/// must be its root window.
#[expect(clippy::too_many_arguments, reason = "Gamescope X11 focus helper")]
pub(super) unsafe fn set_gamescope_pid_window_focus(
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
    let val: c_ulong = if active { app_id as c_ulong } else { 0 };
    // SAFETY: Caller guarantees `dpy` and `root_win` are valid for X11 queries and updates.
    let updated = unsafe {
        with_root_children(x, dpy, root_win, |slice| {
            let mut updated = 0usize;
            for &child in slice {
                if child == 0 || is_peer_xid(child) {
                    continue;
                }
                if window_net_wm_pid(x, dpy, child, gs.net_wm_pid) != Some(target_pid) {
                    continue;
                }
                let Some(attrs) = viewable_window_attrs(x, dpy, child) else {
                    continue;
                };
                if attrs.override_redirect != 0 {
                    continue;
                }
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
                eprintln!(
                    "peerparty: gamescope: launcher focus {} (pid={target_pid} xid={child:#x} STEAM_GAME={val})",
                    if active { "restored" } else { "yielded" }
                );
                updated += 1;
            }
            updated
        })
    }
    .unwrap_or(0);
    if updated > 0 {
        // SAFETY: `dpy` is a valid X11 connection.
        unsafe { (x.flush)(dpy) };
    }
    updated
}

/// Yields (`active = false`) or restores (`active = true`) Gamescope focus on the current
/// launcher process's X11 window without unmapping it. Keeping the launcher mapped avoids
/// Gamescope dropping back to Steam Gaming Mode (or winit/eframe stalling on an unmapped
/// root viewport) when a child session closes.
pub fn set_gamescope_app_focus(active: bool) -> usize {
    if !peerparty_rt::linux_display::in_gamescope() {
        return 0;
    }
    with_default_x11_display(false, |x, dpy, _screen, root_win| {
        let gs = GamescopeAtoms::intern(x, dpy);
        // SAFETY: `dpy` is valid and the atom name is a static NUL-terminated C string.
        let net_active_window = unsafe { (x.intern)(dpy, c"_NET_ACTIVE_WINDOW".as_ptr(), 0) };
        let focused_app = read_cardinal_property(x, dpy, root_win, gs.focused_app);
        let steam_app = std::env::var("SteamAppId").ok();
        let steam_game = std::env::var("SteamGameId").ok();
        if !active && LAUNCHER_STEAM_GAME.load(Ordering::Acquire) == 0 {
            let resolved = gamescope_app_steam_game_cardinal(
                true,
                0,
                focused_app,
                steam_app.as_deref(),
                steam_game.as_deref(),
            );
            LAUNCHER_STEAM_GAME.store(resolved, Ordering::Release);
        }
        let cached = LAUNCHER_STEAM_GAME.load(Ordering::Acquire);
        let app_id = gamescope_app_steam_game_cardinal(
            active,
            cached,
            focused_app,
            steam_app.as_deref(),
            steam_game.as_deref(),
        );
        // SAFETY: `dpy` and `root_win` come from `with_default_x11_display`.
        unsafe {
            set_gamescope_pid_window_focus(
                x,
                dpy,
                root_win,
                &gs,
                net_active_window,
                std::process::id(),
                active,
                app_id,
            )
        }
    })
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
    if !peerparty_rt::linux_display::in_gamescope() {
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
    let Some(conn_fn) = x.connection_number else {
        return;
    };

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
        // SAFETY: `ptr` is either null (default DISPLAY) or a static NUL-terminated C string.
        let dpy = unsafe { (x.open)(ptr) };
        if dpy.is_null() {
            continue;
        }
        // SAFETY: `dpy` is a non-null open X11 display connection.
        let screen = unsafe { (x.default_screen)(dpy) };
        // SAFETY: `dpy` and `screen` are valid for querying the root window.
        let root = unsafe { (x.root)(dpy, screen) };
        let a = |n: &CStr| {
            // SAFETY: `dpy` is valid and `n` is a static NUL-terminated C string.
            unsafe { (x.intern)(dpy, n.as_ptr(), 0) }
        };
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
            chosen = Some((
                dpy,
                root,
                focused_app_atom,
                focused_gfx_atom,
                focused_win_atom,
                is_default,
                label,
            ));
            break;
        }
        // SAFETY: `dpy` was opened in this loop and is not stored when unused.
        unsafe { (x.close)(dpy) };
    }

    let Some((dpy, root, focused_app_atom, focused_gfx_atom, focused_win_atom, is_default, label)) =
        chosen
    else {
        peerparty_rt::logging::shell_note(
            "gamescope: focus watcher found no GAMESCOPE_FOCUSED_APP root property",
        );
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

    // SAFETY: `dpy` and `root` are valid open X11 handles owned by this watcher thread.
    unsafe {
        (x.select_input)(dpy, root, PROPERTY_CHANGE_MASK);
        (x.flush)(dpy);
    }

    let (init_app, init_gfx, mut last_active) = read_state();
    GAMESCOPE_STEAM_OVERLAY.store(last_active, Ordering::Release);
    peerparty_rt::logging::shell_note(&format!(
        "gamescope: focus watcher attached (display={label} our_app={our_app_id:?} focused_app={init_app:?} focused_gfx={init_gfx:?} steam_overlay={last_active})"
    ));

    // SAFETY: `dpy` is a valid open X11 connection.
    let fd = unsafe { conn_fn(dpy) };
    let mut ev: [c_long; 24] = [0; 24];
    loop {
        // SAFETY: `dpy` is a valid open X11 connection.
        while unsafe { (x.pending)(dpy) } > 0 {
            // SAFETY: `ev` matches the 24-`c_long` size of `XEvent`.
            unsafe { (x.next_event)(dpy, &mut ev) };
            // SAFETY: `XEvent` is a C union aligned to `c_long`; reading `XPropertyEvent` is valid
            // when inspecting its common leading `type_` field and matching `PROPERTY_NOTIFY`.
            let prop: &XPropertyEvent =
                unsafe { &*(&ev as *const [c_long; 24]).cast::<XPropertyEvent>() };
            if prop.type_ == PROPERTY_NOTIFY
                && (prop.atom == focused_app_atom
                    || prop.atom == focused_gfx_atom
                    || prop.atom == focused_win_atom)
            {
                let (f_app, f_gfx, active) = read_state();
                if active != last_active {
                    last_active = active;
                    GAMESCOPE_STEAM_OVERLAY.store(active, Ordering::Release);
                    peerparty_rt::logging::shell_note(&format!(
                        "gamescope: focus changed (focused_app={f_app:?} focused_gfx={f_gfx:?} steam_overlay={active})"
                    ));
                }
            }
        }
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `pfd` points to one initialized `pollfd` for the X11 connection fd.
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
    // SAFETY: `dpy` is owned by this thread and closed once on exit.
    unsafe { (x.close)(dpy) };
}

/// Pushes viewable Proton/Wine XWayland child game windows below PeerParty's native
/// Wayland compositor windows on Plasma/GNOME Wayland (setting `_NET_WM_STATE_BELOW`,
/// `_NET_WM_STATE_SKIP_TASKBAR`, `_NET_WM_STATE_SKIP_PAGER`, and lowering them in X11
/// stacking) without iconifying them so DXVK/Vulkan swapchains keep presenting smoothly.
pub fn demote_xwayland_game_windows() -> usize {
    with_default_x11_display(true, |x, dpy, _screen, root_win| {
        let a = |name: &CStr| {
            // SAFETY: `dpy` is valid and `name` is a static NUL-terminated C string.
            unsafe { (x.intern)(dpy, name.as_ptr(), 0) }
        };
        let wine_style = a(c"_WINE_HWND_STYLE");
        let wine_exstyle = a(c"_WINE_HWND_EXSTYLE");
        let net_wm_pid = a(c"_NET_WM_PID");
        let net_wm_state = a(c"_NET_WM_STATE");
        let below = a(c"_NET_WM_STATE_BELOW");
        let skip_taskbar = a(c"_NET_WM_STATE_SKIP_TASKBAR");
        let skip_pager = a(c"_NET_WM_STATE_SKIP_PAGER");
        let self_pid = std::process::id();
        // SAFETY: `dpy` and `root_win` come from `with_default_x11_display`.
        let demoted = unsafe {
            with_root_children(x, dpy, root_win, |slice| {
                let mut demoted = 0usize;
                for &child in slice {
                    if child == 0 || is_peer_xid(child) {
                        continue;
                    }
                    let pid = window_net_wm_pid(x, dpy, child, net_wm_pid);
                    if pid == Some(self_pid) || pid.is_some_and(is_steam_process) {
                        continue;
                    }
                    let has_wine = read_cardinal_property_raw(x, dpy, child, wine_style).is_some()
                        || read_cardinal_property_raw(x, dpy, child, wine_exstyle).is_some();
                    let is_session = pid.is_some_and(is_session_pid);
                    if (!has_wine && !is_session) || viewable_window_attrs(x, dpy, child).is_none()
                    {
                        continue;
                    }
                    if net_wm_state != 0 {
                        if below != 0 && skip_taskbar != 0 {
                            send_ewmh_client_message(
                                x,
                                dpy,
                                root_win,
                                child,
                                net_wm_state,
                                [1, below as c_long, skip_taskbar as c_long, 1, 0],
                            );
                        } else if below != 0 {
                            send_ewmh_client_message(
                                x,
                                dpy,
                                root_win,
                                child,
                                net_wm_state,
                                [1, below as c_long, 0, 1, 0],
                            );
                        } else if skip_taskbar != 0 {
                            send_ewmh_client_message(
                                x,
                                dpy,
                                root_win,
                                child,
                                net_wm_state,
                                [1, skip_taskbar as c_long, 0, 1, 0],
                            );
                        }
                        if skip_pager != 0 {
                            send_ewmh_client_message(
                                x,
                                dpy,
                                root_win,
                                child,
                                net_wm_state,
                                [1, skip_pager as c_long, 0, 1, 0],
                            );
                        }
                    }
                    if let Some(lower) = x.lower_window {
                        lower(dpy, child);
                    }
                    demoted += 1;
                }
                demoted
            })
        }
        .unwrap_or(0);
        if demoted > 0 {
            // SAFETY: `dpy` is a valid open X11 display connection.
            unsafe { (x.flush)(dpy) };
        }
        demoted
    })
}

/// Iconifies and lowers any viewable Steam X11 windows during an automated SteamOS
/// appliance handoff so Steam's login/splash/library window never pops up over the
/// loading curtain or Monitor 0.
pub fn minimize_steam_windows() -> usize {
    with_default_x11_display(true, |x, dpy, screen, root_win| {
        let a = |name: &CStr| {
            // SAFETY: `dpy` is valid and `name` is a static NUL-terminated C string.
            unsafe { (x.intern)(dpy, name.as_ptr(), 0) }
        };
        let net_wm_pid = a(c"_NET_WM_PID");
        let net_wm_state = a(c"_NET_WM_STATE");
        let below = a(c"_NET_WM_STATE_BELOW");
        let skip_taskbar = a(c"_NET_WM_STATE_SKIP_TASKBAR");
        // SAFETY: `dpy` and `root_win` come from `with_default_x11_display`.
        let minimized = unsafe {
            with_root_children(x, dpy, root_win, |slice| {
                let mut minimized = 0usize;
                for &child in slice {
                    if child == 0 || is_peer_xid(child) {
                        continue;
                    }
                    let Some(pid) = window_net_wm_pid(x, dpy, child, net_wm_pid) else {
                        continue;
                    };
                    if !is_steam_process(pid) || viewable_window_attrs(x, dpy, child).is_none() {
                        continue;
                    }
                    if net_wm_state != 0 && below != 0 && skip_taskbar != 0 {
                        send_ewmh_client_message(
                            x,
                            dpy,
                            root_win,
                            child,
                            net_wm_state,
                            [1, below as c_long, skip_taskbar as c_long, 1, 0],
                        );
                    }
                    if let Some(lower) = x.lower_window {
                        lower(dpy, child);
                    }
                    if let Some(iconify) = x.iconify_window {
                        iconify(dpy, child, screen);
                    }
                    minimized += 1;
                }
                minimized
            })
        }
        .unwrap_or(0);
        if minimized > 0 {
            // SAFETY: `dpy` is a valid open X11 display connection.
            unsafe { (x.flush)(dpy) };
        }
        minimized
    })
}

pub(super) struct GamescopeAtoms {
    pub(super) steam_game: Atom,
    pub(super) steam_overlay: Atom,
    pub(super) steam_notification: Atom,
    pub(super) steam_bigpicture: Atom,
    pub(super) external_overlay: Atom,
    pub(super) mangoapp: Atom,
    pub(super) wine_hwnd_style: Atom,
    pub(super) wine_hwnd_exstyle: Atom,
    pub(super) net_wm_pid: Atom,
    pub(super) net_wm_state: Atom,
    pub(super) skip_taskbar: Atom,
    pub(super) skip_pager: Atom,
    pub(super) focused_app: Atom,
    pub(super) focused_app_gfx: Atom,
    pub(super) focused_window: Atom,
}

impl GamescopeAtoms {
    pub(super) fn intern(x: &X, dpy: *mut Display) -> Self {
        let a = |n: &CStr| {
            // SAFETY: `dpy` is valid and `n` is a static NUL-terminated C string.
            unsafe { (x.intern)(dpy, n.as_ptr(), 0) }
        };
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
#[expect(clippy::too_many_arguments, reason = "window demotion predicate")]
pub(super) fn should_demote_gamescope_window(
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
///
/// # Safety
/// `dpy` must be a valid open X11 `Display` connection returned by `x.open`.
pub(super) unsafe fn demote_gamescope_child_window(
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
    // SAFETY: `XWindowAttributes` is plain-old-data and valid when zero-initialized.
    let mut attrs: XWindowAttributes = unsafe { std::mem::zeroed() };
    let has_attrs = x.get_window_attributes.is_some_and(|f| {
        // SAFETY: Caller guarantees `dpy` is valid and `attrs` is writable.
        unsafe { f(dpy, child, &mut attrs) != 0 }
    });
    let viewable = has_attrs && attrs.map_state == IS_VIEWABLE;
    let (w, h) = if has_attrs {
        (attrs.width, attrs.height)
    } else {
        (0, 0)
    };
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
    // SAFETY: Caller guarantees `dpy` is valid and `zero` outlives `XChangeProperty`.
    unsafe {
        (x.change_property)(
            dpy,
            child,
            gs.steam_game,
            XA_CARDINAL,
            32,
            0,
            (&zero as *const c_ulong).cast(),
            1,
        );
        if let Some(lower) = x.lower_window {
            lower(dpy, child);
        }
    }
    peerparty_rt::logging::shell_note(&format!(
        "gamescope: demoted child xid={child:#x} ({w}x{h}@{},{} or={} wine={} pid={pid:?} steam_game={steam_game:?}->0 force={})",
        if has_attrs { attrs.x } else { 0 },
        if has_attrs { attrs.y } else { 0 },
        if has_attrs {
            attrs.override_redirect
        } else {
            -1
        },
        u8::from(has_wine),
        u8::from(force_rewrite),
    ));
    true
}

/// Sweeps Gamescope's X11 root children to zero `STEAM_GAME` on viewable child game
/// windows and, when `dump_reason` is `Some`, logs a compact snapshot of Gamescope's
/// focus properties and viewable top-level X11 windows to the shell log for diagnostics.
///
/// # Safety
/// `dpy` must be a valid open X11 `Display` connection returned by `x.open`, and `root_win`
/// must be its root window.
#[expect(clippy::too_many_arguments, reason = "Gamescope X11 sweep helper")]
pub(super) unsafe fn sweep_gamescope_windows(
    x: &X,
    dpy: *mut Display,
    root_win: Window,
    comp_win: Window,
    gs: &GamescopeAtoms,
    self_pid: u32,
    force_rewrite: bool,
    dump_reason: Option<&str>,
) {
    // SAFETY: Caller guarantees `dpy` and `root_win` are valid for X11 tree inspection and updates.
    unsafe {
        with_root_children(x, dpy, root_win, |slice| {
            let mut demoted_any = false;
            for &child in slice {
                if demote_gamescope_child_window(
                    x,
                    dpy,
                    child,
                    comp_win,
                    gs,
                    self_pid,
                    force_rewrite,
                ) {
                    demoted_any = true;
                }
            }
            if demoted_any {
                (x.flush)(dpy);
            }
            if let Some(reason) = dump_reason {
                let f_app = read_cardinal_property_raw(x, dpy, root_win, gs.focused_app);
                let f_gfx = read_cardinal_property_raw(x, dpy, root_win, gs.focused_app_gfx);
                let f_win = read_cardinal_property_raw(x, dpy, root_win, gs.focused_window);
                let mut x_focus: Window = 0;
                let mut revert: c_int = 0;
                if let Some(get_focus) = x.get_input_focus {
                    get_focus(dpy, &mut x_focus, &mut revert);
                }
                let mut items = Vec::new();
                for &child in slice {
                    let mut attrs: XWindowAttributes = std::mem::zeroed();
                    let ok = x
                        .get_window_attributes
                        .is_some_and(|f| f(dpy, child, &mut attrs) != 0);
                    if !ok || attrs.map_state != IS_VIEWABLE {
                        continue;
                    }
                    if items.len() >= 12 {
                        items.push("...".to_string());
                        break;
                    }
                    let pid = window_net_wm_pid(x, dpy, child, gs.net_wm_pid);
                    let app = read_cardinal_property_raw(x, dpy, child, gs.steam_game);
                    let wine = read_cardinal_property_raw(x, dpy, child, gs.wine_hwnd_style)
                        .is_some()
                        || read_cardinal_property_raw(x, dpy, child, gs.wine_hwnd_exstyle)
                            .is_some();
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
                peerparty_rt::logging::shell_note(&format!(
                    "gamescope[{reason}]: focus_app={f_app:?} focus_gfx={f_gfx:?} focus_win={f_win:#x?} x_focus={x_focus:#x} tree=[{}]",
                    items.join(", "),
                ));
            }
        });
    }
}

/// Whether the compositor window should reclaim top X11 stacking when obscured by a
/// newly mapped game window (or when a pane comes live / ShellUi opens).
///
/// Under Gamescope (`in_gs`), Steam's own menus live on a separate Wayland overlay plane,
/// so any X11 window obscuring the compositor is a child Proton/Wine game window. On
/// Desktop Mode (`!in_gs`), only reclaim while an overlay is open or PeerParty is focused
/// so Alt-Tab to unrelated desktop apps stays unobstructed.
pub(super) fn should_reclaim_stacking(in_gs: bool, overlay_open: bool, peer_focused: bool) -> bool {
    in_gs || overlay_open || peer_focused
}

/// True if any pane slot transitioned from not-live to live (a newly mapped game window
/// just delivered its first frame and may have stacked above the compositor in X11).
pub(crate) fn pane_became_live(prev: &[bool], now: &[bool]) -> bool {
    now.iter()
        .enumerate()
        .any(|(i, &live)| live && !prev.get(i).copied().unwrap_or(false))
}

/// Raises PeerParty's compositor window above child Proton/Wine game windows and, when
/// `reclaim_focus` is true (Gamescope or ShellUi/overlay open), requests active X11 focus.
///
/// # Safety
/// `dpy` must be a valid open X11 `Display` connection returned by `x.open`, and `root_win`
/// must be its root window.
#[expect(clippy::too_many_arguments, reason = "compositor X11 raise helper")]
pub(super) unsafe fn raise_compositor_window(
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
        send_ewmh_client_message(
            x,
            dpy,
            root_win,
            win,
            net_wm_state,
            [1, above as c_long, 0, 1, 0],
        );
    }
    if let Some(raise) = x.raise_window {
        // SAFETY: Caller guarantees `dpy` is valid and `win` is the compositor window.
        unsafe { raise(dpy, win) };
    }
    if reclaim_focus {
        if net_active_window != 0 {
            send_ewmh_client_message(x, dpy, root_win, win, net_active_window, [1, 0, 0, 0, 0]);
        }
        if let Some(set_focus) = x.set_input_focus {
            // RevertToParent (2), CurrentTime (0).
            // SAFETY: Caller guarantees `dpy` is valid and `win` is the compositor window.
            unsafe { set_focus(dpy, win, 2, 0) };
        }
    }
    // SAFETY: Caller guarantees `dpy` is valid.
    unsafe { (x.flush)(dpy) };
}
