//! X11 compositor window thread: window creation, Vulkan surface setup, event pumping,
//! and frame blitting loop.

use std::ffi::{CStr, c_int, c_long, c_ulong};
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::time::Instant;

use crate::linux_present;
use peerparty_gfx::vkblit::{Blitter, vkfn};
use peerparty_rt::display::MonitorBounds;

use super::ffi::{
    Atom, BUTTON_PRESS_MASK, BUTTON_RELEASE_MASK, Cursor, Display, FOCUS_CHANGE_MASK,
    KEY_PRESS_MASK, KEY_RELEASE_MASK, LEAVE_WINDOW_MASK, POINTER_MOTION_MASK, STRUCTURE_NOTIFY,
    SUBSTRUCTURE_NOTIFY_MASK, VISIBILITY_CHANGE_MASK, Window, X, XA_ATOM, XA_CARDINAL,
    XA_WM_NORMAL_HINTS, XA_WM_SIZE_HINTS, create_blank_cursor, ensure_nonfatal_x11_errors,
    read_cardinal_property, send_ewmh_client_message, xinerama_monitor_index,
};
use super::focus::{PEER_FOCUSED, PeerXidGuard, should_hide_x11_cursor};
use super::gamescope::{
    GAMESCOPE_NON_STEAM_GAME_ID, GamescopeAtoms, PidFocusRequest, RaiseCompositorRequest,
    SweepRequest, parse_host_pid, raise_compositor_window, resolve_gamescope_steam_game_id,
    set_gamescope_pid_window_focus, should_reclaim_stacking, sweep_gamescope_windows,
};
use super::swapchain::{SwapFns, drop_swap, make_swap};
use super::{
    Shared, apply_pending_bounds_update, lock, pending_bounds_moves_window, sync_swap_extent,
};

mod events;

use events::{InputTrack, pump_events};

struct X11Win {
    x: &'static X,
    dpy: *mut Display,
    root_win: Window,
    win: Window,
    x11_fd: c_int,
    delete: Atom,
    net_wm_state: Atom,
    fullscreen: Atom,
    above_atom: Atom,
    net_active_window: Atom,
    fs_mons_atom: Atom,
    net_wm_pid: Atom,
    in_gs: bool,
    gs_atoms: Option<GamescopeAtoms>,
    self_pid_u32: u32,
}

impl X11Win {
    fn configure_initial_properties(
        &mut self,
        target_bounds: MonitorBounds,
        w: u32,
        h: u32,
        title: &CStr,
    ) -> Option<usize> {
        let x = self.x;
        let dpy = self.dpy;
        let win = self.win;
        // SAFETY: `dpy` and `win` are live X11 handles created by `X11Win::create`.
        let atom = |n: &CStr| unsafe { (x.intern)(dpy, n.as_ptr(), 0) };
        let xinerama_idx = xinerama_monitor_index(x, dpy, target_bounds);
        // SAFETY: `dpy`, `win`, `root_win`, and all property buffers are live and properly sized
        // for the 32-bit `XChangeProperty` / `XSetWMProtocols` / `XStoreName` calls below.
        unsafe {
            (x.store_name)(dpy, win, title.as_ptr());
            (x.set_protocols)(dpy, win, &mut self.delete, 1);
            // Strip window borders via _MOTIF_WM_HINTS so multi-monitor windows sit cleanly
            // borderless on their exact target monitor even before EWMH fullscreen applies.
            let motif_hints: [c_ulong; 5] = [2, 0, 0, 0, 0]; // flags = MWM_HINTS_DECORATIONS (2), decorations = 0
            let motif_atom = atom(c"_MOTIF_WM_HINTS");
            (x.change_property)(
                dpy,
                win,
                motif_atom,
                motif_atom,
                32,
                0,
                motif_hints.as_ptr().cast(),
                5,
            );
            // Publish explicit ICCCM WM_NORMAL_HINTS (USPosition | USSize | PPosition | PSize)
            // before mapping so KWin/Mutter fullscreen this window on its exact target monitor
            // rather than clamping or stacking multi-monitor outputs onto Monitor 0.
            let size_hints: [c_long; 18] = [
                0x0F, // USPosition | USSize | PPosition | PSize
                target_bounds.x as c_long,
                target_bounds.y as c_long,
                w as c_long,
                h as c_long,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
            ];
            (x.change_property)(
                dpy,
                win,
                XA_WM_NORMAL_HINTS,
                XA_WM_SIZE_HINTS,
                32,
                0,
                size_hints.as_ptr().cast(),
                18,
            );
            // Set _NET_WM_STATE_FULLSCREEN on every monitor output so desktop panels/taskbars
            // (e.g. KDE Plasma in SteamOS Desktop Mode) never cover multi-monitor game panes.
            if let Some(idx) = xinerama_idx {
                let fs_mons: [c_ulong; 4] = [idx as c_ulong; 4];
                (x.change_property)(
                    dpy,
                    win,
                    self.fs_mons_atom,
                    XA_CARDINAL,
                    32,
                    0,
                    fs_mons.as_ptr().cast(),
                    4,
                );
            }
            if self.in_gs && self.above_atom != 0 {
                let states: [Atom; 2] = [self.fullscreen, self.above_atom];
                (x.change_property)(
                    dpy,
                    win,
                    self.net_wm_state,
                    XA_ATOM,
                    32,
                    0,
                    states.as_ptr().cast(),
                    2,
                );
            } else {
                (x.change_property)(
                    dpy,
                    win,
                    self.net_wm_state,
                    XA_ATOM,
                    32,
                    0,
                    (&self.fullscreen as *const Atom).cast(),
                    1,
                );
            }
            let self_pid = self.self_pid_u32 as c_ulong;
            (x.change_property)(
                dpy,
                win,
                self.net_wm_pid,
                XA_CARDINAL,
                32,
                0,
                (&self_pid as *const c_ulong).cast(),
                1,
            );
        }
        xinerama_idx
    }

    fn map_and_apply_fullscreen(
        &self,
        target_bounds: MonitorBounds,
        w: u32,
        h: u32,
        xinerama_idx: Option<usize>,
    ) {
        let x = self.x;
        let dpy = self.dpy;
        let root_win = self.root_win;
        let win = self.win;
        // SAFETY: `dpy` and `win` are live X11 handles created by `X11Win::create`.
        let atom = |n: &CStr| unsafe { (x.intern)(dpy, n.as_ptr(), 0) };
        let focused_app = if self.in_gs {
            read_cardinal_property(x, dpy, root_win, atom(c"GAMESCOPE_FOCUSED_APP")).or_else(|| {
                read_cardinal_property(x, dpy, root_win, atom(c"GAMESCOPE_FOCUSED_APP_GFX"))
            })
        } else {
            None
        };
        if self.in_gs {
            let drm_n = peerparty_rt::linux_display::connected_drm_count();
            if drm_n >= 2 {
                eprintln!(
                    "peerparty: session: Gamescope exposes 1 virtual output ({drm_n} physical displays detected); switch to SteamOS Desktop Mode for multi-monitor split screen"
                );
            }
        }
        // Stamp STEAM_GAME with Gamescope's live focused app ID (or decoded SteamAppId /
        // SteamGameId) and never set GAMESCOPE_EXTERNAL_OVERLAY so Gamescope treats this
        // compositor window as the primary focusable app window rather than a hidden overlay.
        let steam_game_app = resolve_gamescope_steam_game_id(
            focused_app,
            std::env::var("SteamAppId").ok().as_deref(),
            std::env::var("SteamGameId").ok().as_deref(),
            self.in_gs,
        );
        // SAFETY: `dpy`, `root_win`, and `win` are live X11 handles and all atoms/buffers are valid.
        unsafe {
            if let Some(app) = steam_game_app {
                let app_ul = app as c_ulong;
                (x.change_property)(
                    dpy,
                    win,
                    atom(c"STEAM_GAME"),
                    XA_CARDINAL,
                    32,
                    0,
                    (&app_ul as *const c_ulong).cast(),
                    1,
                );
            }
            (x.select_input)(
                dpy,
                win,
                STRUCTURE_NOTIFY
                    | VISIBILITY_CHANGE_MASK
                    | KEY_PRESS_MASK
                    | KEY_RELEASE_MASK
                    | BUTTON_PRESS_MASK
                    | BUTTON_RELEASE_MASK
                    | POINTER_MOTION_MASK
                    | LEAVE_WINDOW_MASK
                    | FOCUS_CHANGE_MASK,
            );
            if self.in_gs {
                (x.select_input)(dpy, root_win, SUBSTRUCTURE_NOTIFY_MASK);
            }
            (x.move_resize)(dpy, win, target_bounds.x, target_bounds.y, w, h);
            (x.map)(dpy, win);
            if let Some(raise) = x.raise_window {
                raise(dpy, win);
            }
            if self.in_gs {
                let msg = format!(
                    "gamescope: compositor window mapped (xid={win:#x}, STEAM_GAME={steam_game_app:?}, root_focused_app={focused_app:?}, {w}x{h})"
                );
                eprintln!("peerparty: session: {msg}");
                peerparty_rt::logging::shell_note(&msg);
                if let Some(gs) = self.gs_atoms.as_ref() {
                    sweep_gamescope_windows(
                        x,
                        dpy,
                        root_win,
                        gs,
                        SweepRequest {
                            comp_win: win,
                            self_pid: self.self_pid_u32,
                            force_rewrite: false,
                            dump_reason: Some("compositor_mapped"),
                        },
                    );
                }
            }
            if let Some(idx) = xinerama_idx {
                let i = idx as c_long;
                // Send post-map EWMH ClientMessages so WMs like Mutter and KWin Wayland/XWayland
                // bind fullscreen to the exact Xinerama monitor even if pre-map USPosition was ignored.
                send_ewmh_client_message(x, dpy, root_win, win, self.fs_mons_atom, [i, i, i, i, 1]);
                send_ewmh_client_message(
                    x,
                    dpy,
                    root_win,
                    win,
                    self.net_wm_state,
                    [1, self.fullscreen as c_long, 0, 1, 0],
                );
            }
            (x.flush)(dpy);
        }
    }

    fn create(
        x: &'static X,
        target_bounds: MonitorBounds,
        title: &CStr,
    ) -> Option<(Self, u32, u32)> {
        ensure_nonfatal_x11_errors(x);
        // SAFETY: `XOpenDisplay(NULL)` reads `$DISPLAY` and returns null on failure.
        let dpy = unsafe { (x.open)(std::ptr::null()) };
        if dpy.is_null() {
            return None;
        }
        // SAFETY: `dpy` was checked non-null immediately above.
        let screen = unsafe { (x.default_screen)(dpy) };
        // SAFETY: `dpy` and `screen` come from the same live X11 connection.
        let root_win = unsafe { (x.root)(dpy, screen) };
        // SAFETY: `dpy` and `screen` are valid for querying screen dimensions.
        let dpy_w = unsafe { (x.width)(dpy, screen).max(1) as u32 };
        // SAFETY: `dpy` and `screen` are valid for querying screen dimensions.
        let dpy_h = unsafe { (x.height)(dpy, screen).max(1) as u32 };
        let w = if target_bounds.width > 0 {
            target_bounds.width
        } else {
            dpy_w
        };
        let h = if target_bounds.height > 0 {
            target_bounds.height
        } else {
            dpy_h
        };
        // SAFETY: `dpy`, `root_win`, and `screen` belong to the same live X11 connection.
        let win = unsafe {
            (x.create)(
                dpy,
                root_win,
                target_bounds.x,
                target_bounds.y,
                w,
                h,
                0,
                0,
                (x.black)(dpy, screen),
            )
        };
        if win == 0 {
            // SAFETY: `dpy` was opened above and must be closed when window creation fails.
            unsafe { (x.close)(dpy) };
            return None;
        }
        // SAFETY: `dpy` is open and each CStr literal is NUL-terminated.
        let atom = |n: &CStr| unsafe { (x.intern)(dpy, n.as_ptr(), 0) };
        let in_gs = peerparty_rt::linux_display::in_gamescope();
        let x11_fd = x
            .connection_number
            // SAFETY: `dpy` is open and valid for `XConnectionNumber`.
            .map(|cf| unsafe { cf(dpy) })
            .unwrap_or(-1);
        let mut xwin = Self {
            x,
            dpy,
            root_win,
            win,
            x11_fd,
            delete: atom(c"WM_DELETE_WINDOW"),
            net_wm_state: atom(c"_NET_WM_STATE"),
            fullscreen: atom(c"_NET_WM_STATE_FULLSCREEN"),
            above_atom: atom(c"_NET_WM_STATE_ABOVE"),
            net_active_window: atom(c"_NET_ACTIVE_WINDOW"),
            fs_mons_atom: atom(c"_NET_WM_FULLSCREEN_MONITORS"),
            net_wm_pid: atom(c"_NET_WM_PID"),
            in_gs,
            gs_atoms: in_gs.then(|| GamescopeAtoms::intern(x, dpy)),
            self_pid_u32: std::process::id(),
        };
        let xinerama_idx = xwin.configure_initial_properties(target_bounds, w, h, title);
        xwin.map_and_apply_fullscreen(target_bounds, w, h, xinerama_idx);
        Some((xwin, w, h))
    }

    pub(super) fn reclaim_stacking(
        &self,
        force_sweep: bool,
        sweep_tag: Option<&str>,
        force_activate: bool,
    ) {
        // SAFETY: `self.dpy`, `self.root_win`, `self.win`, and interned atoms are valid for this display.
        unsafe {
            if let Some(gs) = self.gs_atoms.as_ref() {
                sweep_gamescope_windows(
                    self.x,
                    self.dpy,
                    self.root_win,
                    gs,
                    SweepRequest {
                        comp_win: self.win,
                        self_pid: self.self_pid_u32,
                        force_rewrite: force_sweep,
                        dump_reason: sweep_tag,
                    },
                );
            }
            raise_compositor_window(
                self.x,
                self.dpy,
                self.root_win,
                RaiseCompositorRequest {
                    win: self.win,
                    net_active_window: self.net_active_window,
                    net_wm_state: self.net_wm_state,
                    above: self.above_atom,
                    in_gs: self.in_gs,
                    reclaim_focus: force_activate,
                },
            );
        }
    }

    fn apply_pending_bounds(&self, shared: &Shared, nb: MonitorBounds) {
        let nw = nb.width.max(1);
        let nh = nb.height.max(1);
        let cur = *lock(&shared.bounds);
        let geom_changed = pending_bounds_moves_window(cur, nb);
        if geom_changed {
            // SAFETY: `self.dpy`, `self.root_win`, `self.win`, and all property arrays are valid.
            unsafe {
                // Temporarily remove EWMH fullscreen so KWin/Mutter honor XMoveResizeWindow
                // when Monitor 0 changes geometry (e.g. Steam Deck dock/undock).
                send_ewmh_client_message(
                    self.x,
                    self.dpy,
                    self.root_win,
                    self.win,
                    self.net_wm_state,
                    [0, self.fullscreen as c_long, 0, 1, 0],
                );
                let size_hints: [c_long; 18] = [
                    0x0F, // USPosition | USSize | PPosition | PSize
                    nb.x as c_long,
                    nb.y as c_long,
                    nw as c_long,
                    nh as c_long,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                ];
                (self.x.change_property)(
                    self.dpy,
                    self.win,
                    XA_WM_NORMAL_HINTS,
                    XA_WM_SIZE_HINTS,
                    32,
                    0,
                    size_hints.as_ptr().cast(),
                    18,
                );
                (self.x.move_resize)(self.dpy, self.win, nb.x, nb.y, nw, nh);
                if let Some(idx) = xinerama_monitor_index(self.x, self.dpy, nb) {
                    let fs_mons: [c_ulong; 4] = [idx as c_ulong; 4];
                    (self.x.change_property)(
                        self.dpy,
                        self.win,
                        self.fs_mons_atom,
                        XA_CARDINAL,
                        32,
                        0,
                        fs_mons.as_ptr().cast(),
                        4,
                    );
                    let i = idx as c_long;
                    send_ewmh_client_message(
                        self.x,
                        self.dpy,
                        self.root_win,
                        self.win,
                        self.fs_mons_atom,
                        [i, i, i, i, 1],
                    );
                } else if let Some(delete_prop) = self.x.delete_property {
                    delete_prop(self.dpy, self.win, self.fs_mons_atom);
                }
                send_ewmh_client_message(
                    self.x,
                    self.dpy,
                    self.root_win,
                    self.win,
                    self.net_wm_state,
                    [1, self.fullscreen as c_long, 0, 1, 0],
                );
                (self.x.flush)(self.dpy);
            }
        }
        // Update DPI (and origin if moved) in place without eagerly rebuilding the Vulkan
        // swapchain before KWin/XWayland processes the resize; ConfigureNotify or
        // VK_ERROR_OUT_OF_DATE_KHR will rebuild the swapchain at the real surface extent.
        apply_pending_bounds_update(shared, nb, geom_changed);
    }

    fn update_cursor(&self, blank_cursor: &mut Cursor, cur_hidden: &mut bool, want_hidden: bool) {
        if want_hidden == *cur_hidden {
            return;
        }
        *cur_hidden = want_hidden;
        if want_hidden {
            if *blank_cursor == 0 {
                *blank_cursor = create_blank_cursor(self.x, self.dpy, self.win);
            }
            if *blank_cursor != 0
                && let Some(define) = self.x.define_cursor
            {
                // SAFETY: `self.dpy`, `self.win`, and non-zero `*blank_cursor` are live on this display.
                unsafe {
                    define(self.dpy, self.win, *blank_cursor);
                    (self.x.flush)(self.dpy);
                }
            }
        } else if let Some(undefine) = self.x.undefine_cursor {
            // SAFETY: `self.dpy` and `self.win` are live on this display.
            unsafe {
                undefine(self.dpy, self.win);
                (self.x.flush)(self.dpy);
            }
        }
    }

    fn destroy_early(&self) {
        // SAFETY: Called once on failure path while `self.dpy` and `self.win` are still open.
        unsafe {
            (self.x.destroy)(self.dpy, self.win);
            (self.x.close)(self.dpy);
        }
    }

    fn teardown(&self, blank_cursor: Cursor) {
        if blank_cursor != 0
            && let Some(free_cursor) = self.x.free_cursor
        {
            // SAFETY: `blank_cursor` was created on `self.dpy` and is freed once during teardown.
            unsafe { free_cursor(self.dpy, blank_cursor) };
        }
        // SAFETY: `self.dpy`, `self.root_win`, `self.win`, and `gs` are valid until destroyed below.
        unsafe {
            if self.in_gs
                && let Some(gs) = self.gs_atoms.as_ref()
                && let Some(host_pid) = parse_host_pid(
                    std::env::var(peerparty_protocol::env::LAUNCHER_PID)
                        .ok()
                        .as_deref(),
                )
            {
                // Hand STEAM_GAME and focus directly back to the parent PeerParty launcher window
                // before destroying the compositor so Gamescope never sees a zero-appID gap.
                let app_id = read_cardinal_property(self.x, self.dpy, self.win, gs.steam_game)
                    .filter(|&a| a != 0)
                    .or_else(|| {
                        resolve_gamescope_steam_game_id(
                            read_cardinal_property(self.x, self.dpy, self.root_win, gs.focused_app),
                            std::env::var("SteamAppId").ok().as_deref(),
                            std::env::var("SteamGameId").ok().as_deref(),
                            true,
                        )
                    })
                    .unwrap_or(GAMESCOPE_NON_STEAM_GAME_ID);
                set_gamescope_pid_window_focus(
                    self.x,
                    self.dpy,
                    self.root_win,
                    gs,
                    self.net_active_window,
                    PidFocusRequest {
                        target_pid: host_pid,
                        active: true,
                        app_id,
                    },
                );
            }
            (self.x.destroy)(self.dpy, self.win);
            (self.x.close)(self.dpy);
        }
    }
}

fn init_vulkan(xwin: &X11Win) -> Option<(Blitter, u64, SwapFns)> {
    type CreateXlib = unsafe extern "system" fn(usize, *const [usize; 5], usize, *mut u64) -> i32;
    type Support = unsafe extern "system" fn(usize, u32, u64, *mut u32) -> i32;

    let (b, surface) = Blitter::new(
        &[c"VK_KHR_surface", c"VK_KHR_xlib_surface"],
        &[c"VK_KHR_swapchain"],
        |vk, instance| {
            let Some(create) = vkfn!(
                vk.instance_fn(instance, c"vkCreateXlibSurfaceKHR"),
                CreateXlib
            ) else {
                return 0;
            };
            // VkXlibSurfaceCreateInfoKHR: sType, pNext, flags, dpy, window.
            let info: [usize; 5] = [1000004000, 0, 0, xwin.dpy as usize, xwin.win as usize];
            let mut s = 0u64;
            // SAFETY: `create` is `vkCreateXlibSurfaceKHR` for `instance`; `xwin.dpy`/`xwin.win`
            // are live X11 handles and `&mut s` is valid.
            unsafe { create(instance, &info, 0, &mut s) };
            s
        },
        |vk, instance, phys, family, surface| {
            let Some(support) = vkfn!(
                vk.instance_fn(instance, c"vkGetPhysicalDeviceSurfaceSupportKHR"),
                Support
            ) else {
                return false;
            };
            let mut yes = 0u32;
            if surface == 0 {
                return false;
            }
            // SAFETY: `support` is loaded from `instance`, `surface` is non-zero, and `&mut yes` is valid.
            let res = unsafe { support(phys, family, surface, &mut yes) };
            res == 0 && yes != 0
        },
    )?;
    let Some(fns) = SwapFns::load(&b) else {
        if surface != 0
            && let Some(destroy_surface) = vkfn!(
                b.vk.instance_fn(b.instance, c"vkDestroySurfaceKHR"),
                unsafe extern "system" fn(usize, u64, usize)
            )
        {
            // SAFETY: `destroy_surface` matches `b.instance` and `surface` is not used afterward.
            unsafe { destroy_surface(b.instance, surface, 0) };
        }
        return None;
    };
    Some((b, surface, fns))
}

fn poll_wait(x11_fd: c_int, shared: &Shared, timeout_ms: c_int) -> bool {
    let mut pfds = [libc::pollfd {
        fd: -1,
        events: libc::POLLIN,
        revents: 0,
    }; 2];
    let mut nfds = 0usize;
    if x11_fd >= 0
        && let Some(pfd) = pfds.get_mut(nfds)
    {
        pfd.fd = x11_fd;
        nfds += 1;
    }
    if let Some(w) = &shared.wake
        && let Some(pfd) = pfds.get_mut(nfds)
    {
        pfd.fd = w.read_fd;
        nfds += 1;
    }
    if nfds > 0 {
        // SAFETY: `pfds` is a stack array of length 2 and `nfds` is 1 or 2.
        let rc = unsafe { libc::poll(pfds.as_mut_ptr(), nfds as libc::nfds_t, timeout_ms) };
        if rc > 0
            && x11_fd >= 0
            && pfds
                .first()
                .is_some_and(|p| p.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0)
        {
            shared.close.store(true, Ordering::Release);
            return false;
        }
    } else {
        let ms = if timeout_ms < 0 {
            16
        } else {
            timeout_ms as u64
        };
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
    true
}

/// Returns `true` only when cursor visibility depends on mouse idle elapsed time.
fn needs_idle_elapsed(hide_cursor: bool, idle_hide_cursor: bool) -> bool {
    !hide_cursor && idle_hide_cursor
}

/// The window's thread: creates the X11 window at `target_bounds`, sets up Vulkan
/// presentation, pumps X11 input/configure/close events, and blits panes + overlay.
pub(super) fn run(
    shared: &Shared,
    monitor: usize,
    target_bounds: MonitorBounds,
    title: &CStr,
    ready: &mpsc::Sender<bool>,
) {
    let Some(x) = X::get() else {
        let _ = ready.send(false);
        return;
    };
    let Some((xwin, w, h)) = X11Win::create(x, target_bounds, title) else {
        let _ = ready.send(false);
        return;
    };
    shared.xid.store(xwin.win, Ordering::Release);
    let _peer_guard = PeerXidGuard::register(xwin.win);
    {
        let mut b = lock(&shared.bounds);
        b.width = w;
        b.height = h;
    }

    let Some((mut b, surface, f)) = init_vulkan(&xwin) else {
        shared.xid.store(0, Ordering::Release);
        xwin.destroy_early();
        let _ = ready.send(false);
        return;
    };
    *lock(&shared.host_dmabuf_caps) = b.host_dmabuf_caps();
    let mut cur_sync = shared.sync_interval.load(Ordering::Acquire);
    let mut cur_upscale = shared.upscale.load(Ordering::Acquire);
    let mut swap = make_swap(&mut b, &f, surface, (w, h), cur_sync, None);
    shared.supports_gpu_egui.store(
        b.has_gpu_egui() && swap.as_ref().is_some_and(|s| s.can_render_target),
        Ordering::Release,
    );
    let _ = ready.send(swap.is_some());
    if swap.is_none() {
        // SAFETY: `f.destroy_surface` matches `b.instance` and no swapchain exists on `surface`.
        unsafe { (f.destroy_surface)(b.instance, surface, 0) };
        drop(b);
        shared.xid.store(0, Ordering::Release);
        xwin.destroy_early();
        return;
    }
    if let Some(s) = &swap {
        let mut bnd = lock(&shared.bounds);
        bnd.width = s.size.0;
        bnd.height = s.size.1;
    }

    let mut pl = linux_present::PresentLoop::new();
    let mut blank_cursor: Cursor = 0;
    let mut cur_cursor_hidden = false;
    let mut x11_hangup = false;
    let mut track = InputTrack {
        last_mouse_at: Instant::now(),
        last_ptr: None,
        last_raise: None,
        session_pids_scratch: Vec::new(),
    };
    let mut event = [0 as c_long; 24];

    while !shared.quit.load(Ordering::Acquire) {
        if let Some(w) = &shared.wake {
            w.drain();
        }
        let resize = pump_events(
            &xwin,
            shared,
            monitor,
            pl.overlay_open(),
            &mut event,
            &mut track,
        );
        if let Some((wx, wy)) = lock(&shared.pending_warp).take() {
            track.last_ptr = Some((wx, wy));
            if let Some(warp) = xwin.x.warp_pointer {
                // SAFETY: `xwin.dpy` and `xwin.win` are live on this display.
                unsafe {
                    warp(xwin.dpy, 0, xwin.win, 0, 0, 0, 0, wx, wy);
                    (xwin.x.flush)(xwin.dpy);
                }
            }
        }
        if let Some(nb) = lock(&shared.pending_bounds).take() {
            xwin.apply_pending_bounds(shared, nb);
            pl.dirty = true;
        }
        let hide_cursor = shared.hide_cursor.load(Ordering::Acquire);
        let idle_hide_cursor = shared.idle_hide_cursor.load(Ordering::Acquire);
        let idle_elapsed = if needs_idle_elapsed(hide_cursor, idle_hide_cursor) {
            track.last_mouse_at.elapsed()
        } else {
            std::time::Duration::ZERO
        };
        let want_cursor_hidden =
            should_hide_x11_cursor(hide_cursor, idle_hide_cursor, idle_elapsed);
        xwin.update_cursor(
            &mut blank_cursor,
            &mut cur_cursor_hidden,
            want_cursor_hidden,
        );

        let want_sync = shared.sync_interval.load(Ordering::Acquire);
        let sync_mode_changed = (want_sync == 0) != (cur_sync == 0);
        cur_sync = want_sync;
        let rebuild_size = if let Some(size) = resize
            && (swap.as_ref().is_none_or(|s| s.size != size) || sync_mode_changed)
        {
            Some((size, true))
        } else if sync_mode_changed {
            let size = swap.as_ref().map_or_else(
                || {
                    let bnd = *lock(&shared.bounds);
                    (bnd.width, bnd.height)
                },
                |s| s.size,
            );
            Some((size, false))
        } else {
            None
        };
        if let Some((size, update_bounds)) = rebuild_size {
            b.wait();
            swap = make_swap(&mut b, &f, surface, size, cur_sync, swap.take());
            shared.supports_gpu_egui.store(
                b.has_gpu_egui() && swap.as_ref().is_some_and(|s| s.can_render_target),
                Ordering::Release,
            );
            if update_bounds {
                let new_size = swap.as_ref().map_or(size, |s| s.size);
                {
                    let mut bnd = lock(&shared.bounds);
                    bnd.width = new_size.0;
                    bnd.height = new_size.1;
                }
                shared.resized.store(true, Ordering::Release);
            }
            pl.last_present = None;
            pl.dirty = true;
        }

        if pl.sync_overlays(shared) {
            xwin.reclaim_stacking(true, Some("shell_open"), true);
            track.last_raise = Some(Instant::now());
        }
        let want_upscale = shared.upscale.load(Ordering::Acquire);
        if want_upscale != cur_upscale {
            cur_upscale = want_upscale;
            pl.dirty = true;
        }
        let (poll, live_change) = pl.sync_wants_and_poll(shared, &mut b);
        if let Some((newly_live, _)) = live_change {
            let overlay_active = pl.overlay_open();
            if newly_live
                && should_reclaim_stacking(
                    xwin.in_gs,
                    overlay_active,
                    PEER_FOCUSED.load(Ordering::Acquire),
                )
            {
                xwin.reclaim_stacking(true, Some("pane_live"), xwin.in_gs || overlay_active);
                track.last_raise = Some(Instant::now());
            }
        }
        if !pl.step_present(
            crate::linux_present::StepPresentArgs {
                backend: "x11",
                monitor,
                shared,
                cur_sync,
                cur_upscale,
                poll,
                b: &mut b,
                f: &f,
                swap: &mut swap,
            },
            |timeout_ms| {
                if !poll_wait(xwin.x11_fd, shared, timeout_ms) {
                    peerparty_rt::logging::shell_note(&format!(
                        "x11: mon {monitor} poll exit: compositor-hangup"
                    ));
                    x11_hangup = true;
                    return false;
                }
                true
            },
            |b, swap| {
                let bnd = *lock(&shared.bounds);
                *swap = make_swap(
                    b,
                    &f,
                    surface,
                    (bnd.width, bnd.height),
                    cur_sync,
                    swap.take(),
                );
                shared.supports_gpu_egui.store(
                    b.has_gpu_egui() && swap.as_ref().is_some_and(|s| s.can_render_target),
                    Ordering::Release,
                );
                swap.as_ref()
                    .is_some_and(|ns| sync_swap_extent(shared, ns.size))
            },
        ) {
            break;
        }
    }
    pl.detach_all_rings();
    b.wait();
    if let Some(s) = swap.take() {
        drop_swap(&mut b, &f, s);
    }
    // SAFETY: `b.wait()` completed and any swapchain was destroyed above before freeing `surface`.
    unsafe { (f.destroy_surface)(b.instance, surface, 0) };
    drop(b);
    shared.supports_gpu_egui.store(false, Ordering::Release);
    shared.xid.store(0, Ordering::Release);
    // Skip teardown on hangup: calling XCloseDisplay on a dead socket triggers a fatal
    // XIOError handler that calls exit(1) and kills the whole process.
    if !x11_hangup {
        xwin.teardown(blank_cursor);
    }
}
