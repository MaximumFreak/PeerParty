//! X11 compositor window thread: window creation, Vulkan surface setup, event pumping,
//! and frame blitting loop.

use std::ffi::{CStr, c_char, c_int, c_long, c_ulong};
use std::sync::atomic::Ordering;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use peerparty_protocol::input_shm::{MOUSE_LEFT, MOUSE_MIDDLE, MOUSE_RIGHT, MOUSE_X1, MOUSE_X2};

use peerparty_launcher_rt::display::MonitorBounds;
use crate::linux_present;
use peerparty_launcher_gfx::gpu_egui::{EguiLayer, EguiTextureCache};
use peerparty_launcher_gfx::vkblit::{BlitPane, Blitter, OverlayPixels, PRESENT_SRC, Pfn, UNDEFINED, vkfn};

use super::ffi::{
    Atom, BUTTON_PRESS, BUTTON_PRESS_MASK, BUTTON_RELEASE, BUTTON_RELEASE_MASK, CLIENT_MESSAGE,
    CONFIGURE_NOTIFY, Cursor, Display, FOCUS_CHANGE_MASK, FOCUS_IN, FOCUS_OUT, KEY_PRESS,
    KEY_PRESS_MASK, KEY_RELEASE, KEY_RELEASE_MASK, LEAVE_NOTIFY, LEAVE_WINDOW_MASK, MAP_NOTIFY,
    MOTION_NOTIFY, POINTER_MOTION_MASK, STRUCTURE_NOTIFY, SUBSTRUCTURE_NOTIFY_MASK,
    VISIBILITY_CHANGE_MASK, VISIBILITY_NOTIFY, VISIBILITY_UNOBSCURED, Window, X, XA_ATOM,
    XA_CARDINAL, XA_WM_NORMAL_HINTS, XA_WM_SIZE_HINTS, XButtonEvent, XClientMessageEvent,
    XConfigureEvent, XFocusChangeEvent, XMapEvent, XMotionEvent, XVisibilityEvent,
    create_blank_cursor, ensure_nonfatal_x11_errors, read_cardinal_property,
    send_ewmh_client_message, xinerama_monitor_index,
};
use super::focus::{
    PEER_FOCUSED, PeerXidGuard, focus_belongs_to_peer, is_peer_xid, should_hide_x11_cursor,
    should_ignore_focus_in, should_ignore_focus_out_mode,
};
use super::gamescope::{
    GAMESCOPE_NON_STEAM_GAME_ID, GamescopeAtoms, demote_gamescope_child_window, pane_became_live,
    parse_launcher_pid, raise_compositor_window, resolve_gamescope_steam_game_id,
    set_gamescope_pid_window_focus, should_reclaim_stacking, sweep_gamescope_windows,
};
use super::input::{ForwardedInput, keysym_to_vk, push_forwarded};
use super::swapchain::{OUT_OF_DATE, PresentInfo, SUBOPTIMAL, SwapFns, drop_swap, make_swap};
use super::{
    Shared, Want, apply_pending_bounds_update, effective_egui_layer, effective_overlay, lock,
    pending_bounds_moves_window, sync_swap_extent, update_bounds_origin,
};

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
    fn create(x: &'static X, target_bounds: MonitorBounds, title: &CStr) -> Option<(Self, u32, u32)> {
        ensure_nonfatal_x11_errors(x);
        let dpy = unsafe { (x.open)(std::ptr::null()) };
        if dpy.is_null() {
            return None;
        }
        let screen = unsafe { (x.default_screen)(dpy) };
        let root_win = unsafe { (x.root)(dpy, screen) };
        let dpy_w = unsafe { (x.width)(dpy, screen).max(1) as u32 };
        let dpy_h = unsafe { (x.height)(dpy, screen).max(1) as u32 };
        let w = if target_bounds.width > 0 { target_bounds.width } else { dpy_w };
        let h = if target_bounds.height > 0 { target_bounds.height } else { dpy_h };
        let win = unsafe {
            (x.create)(dpy, root_win, target_bounds.x, target_bounds.y, w, h, 0, 0, (x.black)(dpy, screen))
        };
        let atom = |n: &CStr| unsafe { (x.intern)(dpy, n.as_ptr(), 0) };
        let mut delete = atom(c"WM_DELETE_WINDOW");
        let net_wm_state = atom(c"_NET_WM_STATE");
        let fullscreen = atom(c"_NET_WM_STATE_FULLSCREEN");
        let above_atom = atom(c"_NET_WM_STATE_ABOVE");
        let net_active_window = atom(c"_NET_ACTIVE_WINDOW");
        let fs_mons_atom = atom(c"_NET_WM_FULLSCREEN_MONITORS");
        let net_wm_pid = atom(c"_NET_WM_PID");
        let in_gs = peerparty_launcher_rt::linux_display::in_gamescope();
        let gs_atoms = in_gs.then(|| GamescopeAtoms::intern(x, dpy));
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
            let xinerama_idx = xinerama_monitor_index(x, dpy, target_bounds);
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
            let self_pid = self_pid_u32 as c_ulong;
            (x.change_property)(dpy, win, net_wm_pid, XA_CARDINAL, 32, 0, (&self_pid as *const c_ulong).cast(), 1);
            let focused_app = if in_gs {
                read_cardinal_property(x, dpy, root_win, atom(c"GAMESCOPE_FOCUSED_APP"))
                    .or_else(|| read_cardinal_property(x, dpy, root_win, atom(c"GAMESCOPE_FOCUSED_APP_GFX")))
            } else {
                None
            };
            if in_gs {
                let drm_n = peerparty_launcher_rt::linux_display::connected_drm_count();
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
                peerparty_launcher_rt::logging::shell_note(&msg);
                if let Some(gs) = gs_atoms.as_ref() {
                    sweep_gamescope_windows(x, dpy, root_win, win, gs, self_pid_u32, false, Some("compositor_mapped"));
                }
            }
            if let Some(idx) = xinerama_idx {
                let i = idx as c_long;
                // Send post-map EWMH ClientMessages so WMs like Mutter and KWin Wayland/XWayland
                // bind fullscreen to the exact Xinerama monitor even if pre-map USPosition was ignored.
                send_ewmh_client_message(x, dpy, root_win, win, fs_mons_atom, [i, i, i, i, 1]);
                send_ewmh_client_message(x, dpy, root_win, win, net_wm_state, [1, fullscreen as c_long, 0, 1, 0]);
            }
            (x.flush)(dpy);
        }
        let x11_fd = x.connection_number.map(|cf| unsafe { cf(dpy) }).unwrap_or(-1);
        Some((
            Self {
                x,
                dpy,
                root_win,
                win,
                x11_fd,
                delete,
                net_wm_state,
                fullscreen,
                above_atom,
                net_active_window,
                fs_mons_atom,
                net_wm_pid,
                in_gs,
                gs_atoms,
                self_pid_u32,
            },
            w,
            h,
        ))
    }

    fn reclaim_stacking(&self, force_sweep: bool, sweep_tag: Option<&str>, force_activate: bool) {
        unsafe {
            if let Some(gs) = self.gs_atoms.as_ref() {
                sweep_gamescope_windows(
                    self.x,
                    self.dpy,
                    self.root_win,
                    self.win,
                    gs,
                    self.self_pid_u32,
                    force_sweep,
                    sweep_tag,
                );
            }
            raise_compositor_window(
                self.x,
                self.dpy,
                self.root_win,
                self.win,
                self.net_active_window,
                self.net_wm_state,
                self.above_atom,
                self.in_gs,
                force_activate,
            );
        }
    }

    fn apply_pending_bounds(&self, shared: &Shared, nb: MonitorBounds) {
        let nw = nb.width.max(1);
        let nh = nb.height.max(1);
        let cur = *lock(&shared.bounds);
        let geom_changed = pending_bounds_moves_window(cur, nb);
        if geom_changed {
            unsafe {
                // Temporarily remove EWMH fullscreen so KWin/Mutter honor XMoveResizeWindow
                // when Monitor 0 changes geometry (e.g. Steam Deck dock/undock).
                send_ewmh_client_message(self.x, self.dpy, self.root_win, self.win, self.net_wm_state, [0, self.fullscreen as c_long, 0, 1, 0]);
                let mut size_hints: [c_long; 18] = [0; 18];
                size_hints[0] = 0x0F; // USPosition | USSize | PPosition | PSize
                size_hints[1] = nb.x as c_long;
                size_hints[2] = nb.y as c_long;
                size_hints[3] = nw as c_long;
                size_hints[4] = nh as c_long;
                (self.x.change_property)(self.dpy, self.win, XA_WM_NORMAL_HINTS, XA_WM_SIZE_HINTS, 32, 0, size_hints.as_ptr().cast(), 18);
                (self.x.move_resize)(self.dpy, self.win, nb.x, nb.y, nw, nh);
                if let Some(idx) = xinerama_monitor_index(self.x, self.dpy, nb) {
                    let fs_mons: [c_ulong; 4] = [idx as c_ulong; 4];
                    (self.x.change_property)(self.dpy, self.win, self.fs_mons_atom, XA_CARDINAL, 32, 0, fs_mons.as_ptr().cast(), 4);
                    let i = idx as c_long;
                    send_ewmh_client_message(self.x, self.dpy, self.root_win, self.win, self.fs_mons_atom, [i, i, i, i, 1]);
                } else if let Some(delete_prop) = self.x.delete_property {
                    delete_prop(self.dpy, self.win, self.fs_mons_atom);
                }
                send_ewmh_client_message(self.x, self.dpy, self.root_win, self.win, self.net_wm_state, [1, self.fullscreen as c_long, 0, 1, 0]);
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
                unsafe {
                    define(self.dpy, self.win, *blank_cursor);
                    (self.x.flush)(self.dpy);
                }
            }
        } else if let Some(undefine) = self.x.undefine_cursor {
            unsafe {
                undefine(self.dpy, self.win);
                (self.x.flush)(self.dpy);
            }
        }
    }

    fn destroy_early(&self) {
        unsafe {
            (self.x.destroy)(self.dpy, self.win);
            (self.x.close)(self.dpy);
        }
    }

    fn teardown(&self, blank_cursor: Cursor) {
        if blank_cursor != 0
            && let Some(free_cursor) = self.x.free_cursor
        {
            unsafe { free_cursor(self.dpy, blank_cursor) };
        }
        unsafe {
            if self.in_gs
                && let Some(gs) = self.gs_atoms.as_ref()
                && let Some(launcher_pid) = parse_launcher_pid(std::env::var("PEERPARTY_LAUNCHER_PID").ok().as_deref())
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
                    launcher_pid,
                    true,
                    app_id,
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
    type Gdpa = unsafe extern "system" fn(usize, *const c_char) -> Pfn;

    let (b, surface) = Blitter::new(
        &[c"VK_KHR_surface", c"VK_KHR_xlib_surface"],
        &[c"VK_KHR_swapchain"],
        |vk, instance| {
            let Some(create) = vkfn!(vk.instance_fn(instance, c"vkCreateXlibSurfaceKHR"), CreateXlib) else { return 0 };
            // VkXlibSurfaceCreateInfoKHR: sType, pNext, flags, dpy, window.
            let info: [usize; 5] = [1000004000, 0, 0, xwin.dpy as usize, xwin.win as usize];
            let mut s = 0u64;
            unsafe { create(instance, &info, 0, &mut s) };
            s
        },
        |vk, instance, phys, family, surface| {
            let Some(support) = vkfn!(vk.instance_fn(instance, c"vkGetPhysicalDeviceSurfaceSupportKHR"), Support) else { return false };
            let mut yes = 0u32;
            surface != 0 && unsafe { support(phys, family, surface, &mut yes) } == 0 && yes != 0
        },
    )?;
    let gdpa = b.vk.instance_fn(b.instance, c"vkGetDeviceProcAddr");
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
    })()?;
    Some((b, surface, fns))
}

fn poll_wait(x11_fd: c_int, shared: &Shared, timeout_ms: c_int) {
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
}

struct InputTrack {
    last_mouse_at: Instant,
    last_ptr: Option<(i32, i32)>,
    last_raise: Option<Instant>,
}

fn handle_button_event(shared: &Shared, monitor: usize, ev: &XButtonEvent, down: bool, track: &mut InputTrack) {
    let (cx, cy) = (ev.x, ev.y);
    if down {
        track.last_mouse_at = Instant::now();
    }
    let bnd = *lock(&shared.bounds);
    let (abs_x, abs_y) = (bnd.x.saturating_add(cx), bnd.y.saturating_add(cy));
    crate::unix::input::record_cursor_pos(abs_x, abs_y);
    let captured_here = crate::unix::input::is_captured_on(monitor);
    if captured_here {
        crate::unix::input::push_pos(abs_x, abs_y);
    }
    match ev.button {
        1 => {
            if down && !captured_here {
                *lock(&shared.click) = Some((cx, cy));
            }
            if captured_here {
                crate::unix::input::push_button(true, down);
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
                crate::unix::input::push_button(false, down);
            } else {
                push_forwarded(ForwardedInput::MouseButton { monitor, cx, cy, bit: MOUSE_RIGHT, down });
            }
        }
        4 if down => {
            if captured_here {
                crate::unix::input::push_wheel(1.0);
            } else {
                push_forwarded(ForwardedInput::MouseWheel { monitor, cx, cy, delta: 120 });
            }
        }
        5 if down => {
            if captured_here {
                crate::unix::input::push_wheel(-1.0);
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

fn handle_motion_event(shared: &Shared, monitor: usize, ev: &XMotionEvent, track: &mut InputTrack) {
    track.last_mouse_at = Instant::now();
    let (dx, dy) = match track.last_ptr.replace((ev.x, ev.y)) {
        Some((px, py)) => (ev.x.saturating_sub(px), ev.y.saturating_sub(py)),
        None => (0, 0),
    };
    let bnd = *lock(&shared.bounds);
    let (abs_x, abs_y) = (bnd.x.saturating_add(ev.x), bnd.y.saturating_add(ev.y));
    crate::unix::input::record_cursor_pos(abs_x, abs_y);
    let captured_here = crate::unix::input::is_captured_on(monitor);
    if captured_here {
        crate::unix::input::push_pos(abs_x, abs_y);
    } else {
        push_forwarded(ForwardedInput::MouseMove { monitor, cx: ev.x, cy: ev.y, dx, dy });
    }
}

fn handle_focus_out(xwin: &X11Win, ev: &XFocusChangeEvent, overlay_open: bool, track: &mut InputTrack) {
    if should_ignore_focus_out_mode(ev.mode) {
        return;
    }
    let mut focus_win: Window = 0;
    let peer_focused = xwin.x.get_input_focus.is_some_and(|get_focus| {
        let mut revert: c_int = 0;
        unsafe { get_focus(xwin.dpy, &mut focus_win, &mut revert) };
        xwin.in_gs || focus_belongs_to_peer(xwin.x, xwin.dpy, focus_win, xwin.net_wm_pid)
    });
    if !peer_focused {
        PEER_FOCUSED.store(false, Ordering::Release);
        track.last_ptr = None;
        crate::unix::input::clear_keys();
        push_forwarded(ForwardedInput::ReleaseAll);
    } else if focus_win > 1
        && !is_peer_xid(focus_win)
        && should_reclaim_stacking(xwin.in_gs, overlay_open, true)
        && track.last_raise.is_none_or(|t| t.elapsed() >= Duration::from_millis(100))
    {
        // A child Proton/Wine game window stole focus/stacking (including containers
        // with namespace-local `_NET_WM_PID` under Gamescope): raise PeerParty's
        // compositor back above it.
        xwin.reclaim_stacking(false, None, xwin.in_gs || overlay_open);
        track.last_raise = Some(Instant::now());
    }
}

fn pump_events(
    xwin: &X11Win,
    shared: &Shared,
    monitor: usize,
    overlay_open: bool,
    event: &mut [c_long; 24],
    track: &mut InputTrack,
) -> Option<(u32, u32)> {
    let mut resize = None;
    let mut configure_pos: Option<(i32, i32)> = None;
    let mut need_translate = false;
    while unsafe { (xwin.x.pending)(xwin.dpy) } > 0 {
        unsafe { (xwin.x.next_event)(xwin.dpy, event) };
        let kind = event[0] as c_int;
        match kind {
            CONFIGURE_NOTIFY => {
                let ev = unsafe { &*(event.as_ptr().cast::<XConfigureEvent>()) };
                if ev.window == xwin.win {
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
                if let Some(gs) = xwin.gs_atoms.as_ref() {
                    let ev = unsafe { &*(event.as_ptr().cast::<XMapEvent>()) };
                    if ev.window != xwin.win
                        && unsafe { demote_gamescope_child_window(xwin.x, xwin.dpy, ev.window, xwin.win, gs, xwin.self_pid_u32, true) }
                    {
                        unsafe {
                            raise_compositor_window(
                                xwin.x,
                                xwin.dpy,
                                xwin.root_win,
                                xwin.win,
                                xwin.net_active_window,
                                xwin.net_wm_state,
                                xwin.above_atom,
                                xwin.in_gs,
                                true,
                            );
                        }
                        track.last_raise = Some(Instant::now());
                    }
                }
            }
            CLIENT_MESSAGE => {
                let ev = unsafe { &*(event.as_ptr().cast::<XClientMessageEvent>()) };
                if ev.data[0] as Atom == xwin.delete {
                    shared.close.store(true, Ordering::Release);
                }
            }
            KEY_PRESS | KEY_RELEASE => {
                if let Some(lookup) = xwin.x.lookup_keysym {
                    let sym = unsafe { lookup(event, 0) };
                    if let Some(vk) = keysym_to_vk(sym) {
                        let down = kind == KEY_PRESS;
                        let captured_here = crate::unix::input::push_key_on(monitor, vk, down);
                        if !captured_here && vk <= 0xFF {
                            push_forwarded(ForwardedInput::Key { monitor, vk: vk as u8, down });
                        }
                    }
                }
            }
            BUTTON_PRESS | BUTTON_RELEASE => {
                let ev = unsafe { &*(event.as_ptr().cast::<XButtonEvent>()) };
                handle_button_event(shared, monitor, ev, kind == BUTTON_PRESS, track);
            }
            MOTION_NOTIFY => {
                let ev = unsafe { &*(event.as_ptr().cast::<XMotionEvent>()) };
                handle_motion_event(shared, monitor, ev, track);
            }
            LEAVE_NOTIFY => {
                track.last_ptr = None;
            }
            FOCUS_IN => {
                let ev = unsafe { &*(event.as_ptr().cast::<XFocusChangeEvent>()) };
                if !should_ignore_focus_in(ev.mode, ev.detail) {
                    PEER_FOCUSED.store(true, Ordering::Release);
                }
            }
            FOCUS_OUT => {
                let ev = unsafe { &*(event.as_ptr().cast::<XFocusChangeEvent>()) };
                handle_focus_out(xwin, ev, overlay_open, track);
            }
            VISIBILITY_NOTIFY => {
                let ev = unsafe { &*(event.as_ptr().cast::<XVisibilityEvent>()) };
                if ev.state != VISIBILITY_UNOBSCURED
                    && should_reclaim_stacking(xwin.in_gs, overlay_open, PEER_FOCUSED.load(Ordering::Acquire))
                    && track.last_raise.is_none_or(|t| t.elapsed() >= Duration::from_millis(100))
                {
                    xwin.reclaim_stacking(false, None, xwin.in_gs || overlay_open);
                    track.last_raise = Some(Instant::now());
                }
            }
            _ => {}
        }
    }
    if need_translate
        && let Some(translate) = xwin.x.translate_coordinates
    {
        let mut rx: c_int = 0;
        let mut ry: c_int = 0;
        let mut child: Window = 0;
        let ok = unsafe { translate(xwin.dpy, xwin.win, xwin.root_win, 0, 0, &mut rx, &mut ry, &mut child) };
        if ok != 0 {
            configure_pos = Some((rx, ry));
        }
    }
    if let Some((nx, ny)) = configure_pos {
        update_bounds_origin(shared, nx, ny);
    }
    resize
}

/// The window's thread: creates the X11 window at `target_bounds`, sets up Vulkan
/// presentation, pumps X11 input/configure/close events, and blits panes + overlay.
pub(super) fn run(shared: &Shared, monitor: usize, target_bounds: MonitorBounds, title: &CStr, ready: &mpsc::Sender<bool>) {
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
    let mut cur_sync = shared.sync_interval.load(Ordering::Acquire);
    let mut cur_upscale = shared.upscale.load(Ordering::Acquire);
    let mut swap = make_swap(&mut b, &f, surface, (w, h), cur_sync, None);
    shared.supports_gpu_egui.store(b.has_gpu_egui() && swap.as_ref().is_some_and(|s| s.can_render_target), Ordering::Release);
    let _ = ready.send(swap.is_some());
    if swap.is_none() {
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

    let mut wants: Vec<Want> = Vec::new();
    let mut seen = u64::MAX;
    let mut ov_seen = 0u64;
    let mut egui_seen = 0u64;
    let mut egui_toast_seen = 0u64;
    let mut toast_seen = 0u64;
    let mut stage_seen = 0u64;
    let mut cur_overlay: Option<Arc<OverlayPixels>> = None;
    let mut cur_egui: Option<EguiLayer> = None;
    let mut egui_tex_cache = EguiTextureCache::default();
    let mut cur_egui_toast: Option<EguiLayer> = None;
    let mut egui_toast_tex_cache = EguiTextureCache::default();
    let mut cur_toast: Option<Arc<OverlayPixels>> = None;
    let mut cur_stage: Option<((u32, u32), [f32; 4])> = None;
    let mut takes: Vec<Option<(usize, u32)>> = Vec::new();
    let mut dmabuf_seqs: Vec<u64> = Vec::new();
    let mut live_buf: Vec<bool> = Vec::new();
    let mut last_live: Vec<bool> = Vec::new();
    let mut logged_frame_gen: Vec<Option<u32>> = Vec::new();
    let mut panes_buf: Vec<BlitPane> = Vec::new();
    let mut last_frame_at = Instant::now();
    let mut dirty = true;
    let mut blank_cursor: Cursor = 0;
    let mut cur_cursor_hidden = false;
    let mut last_present: Option<Instant> = None;
    let mut coalescer = linux_present::FrameCoalescer::new();
    let pace_timer = linux_present::PaceTimer::new();
    let mut track = InputTrack { last_mouse_at: Instant::now(), last_ptr: None, last_raise: None };
    let mut event = [0 as c_long; 24];

    while !shared.quit.load(Ordering::Acquire) {
        if let Some(w) = &shared.wake {
            w.drain();
        }
        let resize = pump_events(&xwin, shared, monitor, cur_overlay.is_some() || cur_egui.is_some(), &mut event, &mut track);
        if let Some((wx, wy)) = lock(&shared.pending_warp).take() {
            track.last_ptr = Some((wx, wy));
            if let Some(warp) = xwin.x.warp_pointer {
                unsafe {
                    warp(xwin.dpy, 0, xwin.win, 0, 0, 0, 0, wx, wy);
                    (xwin.x.flush)(xwin.dpy);
                }
            }
        }
        if let Some(nb) = lock(&shared.pending_bounds).take() {
            xwin.apply_pending_bounds(shared, nb);
            dirty = true;
        }
        let want_cursor_hidden = should_hide_x11_cursor(
            shared.hide_cursor.load(Ordering::Acquire),
            shared.idle_hide_cursor.load(Ordering::Acquire),
            track.last_mouse_at.elapsed(),
        );
        xwin.update_cursor(&mut blank_cursor, &mut cur_cursor_hidden, want_cursor_hidden);

        let want_sync = shared.sync_interval.load(Ordering::Acquire);
        let sync_mode_changed = (want_sync == 0) != (cur_sync == 0);
        cur_sync = want_sync;
        if let Some(size) = resize
            && (swap.as_ref().is_none_or(|s| s.size != size) || sync_mode_changed)
        {
            b.wait();
            swap = make_swap(&mut b, &f, surface, size, cur_sync, swap.take());
            shared.supports_gpu_egui.store(b.has_gpu_egui() && swap.as_ref().is_some_and(|s| s.can_render_target), Ordering::Release);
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
            shared.supports_gpu_egui.store(b.has_gpu_egui() && swap.as_ref().is_some_and(|s| s.can_render_target), Ordering::Release);
            last_present = None;
            dirty = true;
        }

        // Check for updated Layout Studio / Overlay pixels, GPU egui overlay, corner-toast fallback, and stage zoom transform.
        {
            let ov = lock(&shared.overlay);
            if ov.0 != ov_seen {
                ov_seen = ov.0;
                let opened = cur_overlay.is_none() && cur_egui.is_none() && ov.1.is_some();
                cur_overlay = ov.1.clone();
                if opened {
                    xwin.reclaim_stacking(true, Some("shell_open"), true);
                    track.last_raise = Some(Instant::now());
                }
                dirty = true;
            }
        }
        {
            let mut eg = lock(&shared.egui_overlay);
            let had_deltas = !eg.deltas.is_empty();
            for d in eg.deltas.drain(..) {
                egui_tex_cache.apply_delta(d);
            }
            if eg.rev != egui_seen {
                egui_seen = eg.rev;
                let opened = cur_overlay.is_none() && cur_egui.is_none() && eg.layer.is_some();
                cur_egui = eg.layer.clone();
                if opened {
                    xwin.reclaim_stacking(true, Some("shell_open"), true);
                    track.last_raise = Some(Instant::now());
                }
                dirty = true;
            } else if had_deltas && cur_egui.is_some() {
                dirty = true;
            }
        }
        {
            let mut et = lock(&shared.egui_toast);
            let had_deltas = !et.deltas.is_empty();
            for d in et.deltas.drain(..) {
                egui_toast_tex_cache.apply_delta(d);
            }
            if et.rev != egui_toast_seen {
                egui_toast_seen = et.rev;
                cur_egui_toast = et.layer.clone();
                if cur_overlay.is_none() && cur_egui.is_none() {
                    dirty = true;
                }
            } else if had_deltas && cur_egui_toast.is_some() && cur_overlay.is_none() && cur_egui.is_none() {
                dirty = true;
            }
        }
        {
            let t = lock(&shared.toast);
            if t.0 != toast_seen {
                toast_seen = t.0;
                cur_toast = t.1.clone();
                if cur_overlay.is_none() && cur_egui.is_none() {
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
        if linux_present::sync_wants(shared, &mut seen, &mut wants, &mut takes, &mut dmabuf_seqs, &mut b) {
            dirty = true;
        }
        let want_upscale = shared.upscale.load(Ordering::Acquire);
        if want_upscale != cur_upscale {
            cur_upscale = want_upscale;
            dirty = true;
        }

        // Each copy's newest frame & RingHeader pacing flags.
        let poll = linux_present::poll_sources(shared, &wants, &mut takes, &mut dmabuf_seqs, &mut live_buf);
        coalescer.note_poll(poll);
        if poll.any_fresh {
            last_frame_at = Instant::now();
        }
        if live_buf != last_live {
            let newly_live = pane_became_live(&last_live, &live_buf);
            last_live.clone_from(&live_buf);
            lock(&shared.live).clone_from(&live_buf);
            let overlay_active = cur_overlay.is_some() || cur_egui.is_some();
            if newly_live && should_reclaim_stacking(xwin.in_gs, overlay_active, PEER_FOCUSED.load(Ordering::Acquire)) {
                xwin.reclaim_stacking(true, Some("pane_live"), xwin.in_gs || overlay_active);
                track.last_raise = Some(Instant::now());
            }
        }
        if swap.is_none() {
            std::thread::sleep(Duration::from_millis(50));
            continue;
        }
        if !coalescer.has_pending_frame() && !dirty {
            // Event-driven wait on X11 socket + host wake pipe: instant wakeup on input,
            // DMA-BUF frame arrival, resize, overlay, or layout changes; adaptive timeout
            // for mmap frame polling only when an SHM fallback pane is active.
            let timeout_ms = linux_present::idle_poll_timeout_ms(
                poll.any_visible_source,
                poll.any_visible_shm,
                last_frame_at.elapsed(),
            );
            poll_wait(xwin.x11_fd, shared, timeout_ms);
            continue;
        }
        let is_mailbox = linux_present::swap_is_mailbox(swap.as_ref());
        let refresh_hz = shared.refresh_hz.load(Ordering::Acquire);
        let mut paced_finish = false;
        match linux_present::pace_action(is_mailbox, cur_sync, refresh_hz, last_present) {
            linux_present::PaceAction::PresentNow => {}
            linux_present::PaceAction::PollMs(timeout_ms) => {
                poll_wait(xwin.x11_fd, shared, timeout_ms);
                continue;
            }
            linux_present::PaceAction::FinishAt(deadline) => {
                paced_finish = true;
                pace_timer.finish_deadline(deadline, &shared.quit);
                if shared.quit.load(Ordering::Acquire) {
                    break;
                }
                let late_poll = linux_present::poll_sources(shared, &wants, &mut takes, &mut dmabuf_seqs, &mut live_buf);
                coalescer.note_poll(late_poll);
                if late_poll.any_fresh {
                    last_frame_at = Instant::now();
                }
            }
        }
        if !paced_finish {
            match coalescer.action(cur_sync, refresh_hz, dirty, last_present, poll.any_visible_shm) {
                linux_present::CoalesceAction::PresentNow => {}
                linux_present::CoalesceAction::WaitMs(timeout_ms) => {
                    poll_wait(xwin.x11_fd, shared, timeout_ms);
                    continue;
                }
            }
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
            shared.supports_gpu_egui.store(b.has_gpu_egui() && swap.as_ref().is_some_and(|s| s.can_render_target), Ordering::Release);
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
        linux_present::build_blit_panes(&wants, &takes, cur_stage, cur_upscale, &mut panes_buf);
        let Some((target, rendered)) = swap.as_ref().and_then(|s| {
            Some((*s.images.get(index as usize)?, *s.rendered.get(index as usize)?))
        }) else {
            continue;
        };
        let active_egui = effective_egui_layer(
            cur_egui.as_ref().map(|layer| (layer, egui_seen, &egui_tex_cache)),
            cur_overlay.is_some(),
            cur_egui_toast.as_ref().map(|layer| (layer, egui_toast_seen, &egui_toast_tex_cache)),
        );
        let active_overlay = if active_egui.is_some() {
            None
        } else {
            effective_overlay(cur_overlay.as_deref(), cur_toast.as_deref())
        };
        let active_overlay_rev = if cur_overlay.is_some() { (ov_seen << 1) | 1 } else { toast_seen << 1 };
        let drawn = b.record_with_egui_fmt(target, swap_size, swap_format, can_render_target, UNDEFINED, PRESENT_SRC, &panes_buf, active_overlay, active_overlay_rev, active_egui);
        if !b.submit(acq_sem, rendered) {
            continue;
        }
        if shared.quit.load(Ordering::Acquire) {
            break;
        }
        let pi = PresentInfo { s_type: 1000001001, next: 0, wait_count: 1, waits: &rendered, swap_count: 1, swaps: &swap_handle, indices: &index, results: std::ptr::null_mut() };
        let r = unsafe { (f.present)(b.queue, &pi) };
        if r == 0 || r == SUBOPTIMAL {
            last_present = Some(linux_present::next_present_timestamp(
                is_mailbox,
                cur_sync,
                shared.refresh_hz.load(Ordering::Acquire),
                last_present,
                Instant::now(),
            ));
        }
        linux_present::finish_drawn_panes("x11", monitor, &wants, &takes, &panes_buf, drawn, &mut logged_frame_gen, swap.as_ref());
        coalescer.on_present(dirty);
        dirty = false;
        if r == OUT_OF_DATE || r == SUBOPTIMAL {
            b.wait();
            let bnd = *lock(&shared.bounds);
            swap = make_swap(&mut b, &f, surface, (bnd.width, bnd.height), cur_sync, swap.take());
            shared.supports_gpu_egui.store(b.has_gpu_egui() && swap.as_ref().is_some_and(|s| s.can_render_target), Ordering::Release);
            let resized = swap.as_ref().is_some_and(|ns| sync_swap_extent(shared, ns.size));
            if r == OUT_OF_DATE || resized {
                last_present = None;
                dirty = true;
            }
        }
    }
    linux_present::detach_all_rings(&wants);
    b.wait();
    if let Some(s) = swap.take() {
        drop_swap(&mut b, &f, s);
    }
    unsafe { (f.destroy_surface)(b.instance, surface, 0) };
    drop(b);
    shared.supports_gpu_egui.store(false, Ordering::Release);
    shared.xid.store(0, Ordering::Release);
    xwin.teardown(blank_cursor);
}
