//! X11 event pumping, pointer/button/focus handling, and Gamescope map-event
//! demotion helpers for `x11::event_loop`.

use std::ffi::{c_int, c_long};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use peerparty_protocol::input_shm::{MOUSE_LEFT, MOUSE_MIDDLE, MOUSE_RIGHT, MOUSE_X1, MOUSE_X2};

use super::X11Win;
use crate::x11::ffi::{
    Atom, BUTTON_PRESS, BUTTON_RELEASE, CLIENT_MESSAGE, CONFIGURE_NOTIFY, FOCUS_IN, FOCUS_OUT,
    KEY_PRESS, KEY_RELEASE, LEAVE_NOTIFY, MAP_NOTIFY, MOTION_NOTIFY, VISIBILITY_NOTIFY,
    VISIBILITY_UNOBSCURED, Window, XButtonEvent, XClientMessageEvent, XConfigureEvent,
    XFocusChangeEvent, XMapEvent, XMotionEvent, XVisibilityEvent,
};
use crate::x11::focus::{
    PEER_FOCUSED, focus_belongs_to_peer, is_peer_xid, should_ignore_focus_in,
    should_ignore_focus_out_mode,
};
use crate::x11::gamescope::{
    RaiseCompositorRequest, demote_gamescope_child_window, raise_compositor_window,
    should_reclaim_stacking,
};
use crate::x11::input::{ForwardedInput, keysym_to_vk, push_forwarded};
use crate::x11::{Shared, lock, update_bounds_origin};

pub(super) struct InputTrack {
    pub(super) last_mouse_at: Instant,
    pub(super) last_ptr: Option<(i32, i32)>,
    pub(super) last_raise: Option<Instant>,
    pub(super) session_pids_scratch: Vec<u32>,
}

fn handle_button_event(
    shared: &Shared,
    monitor: usize,
    ev: &XButtonEvent,
    down: bool,
    track: &mut InputTrack,
) {
    let (cx, cy) = (ev.x, ev.y);
    if down {
        track.last_mouse_at = Instant::now();
    }
    let (ox, oy) = shared.cached_origin();
    let (abs_x, abs_y) = (ox.saturating_add(cx), oy.saturating_add(cy));
    crate::unix::input::record_cursor_pos_on(monitor, abs_x, abs_y);
    let captured_here = crate::unix::input::is_captured_on(monitor);
    if captured_here {
        crate::unix::input::push_pos_on(monitor, abs_x, abs_y);
    }
    match ev.button {
        1 => {
            if down && !captured_here {
                *lock(&shared.click) = Some((cx, cy));
            }
            if captured_here {
                crate::unix::input::push_button(true, down);
            } else {
                push_forwarded(ForwardedInput::MouseButton {
                    monitor,
                    cx,
                    cy,
                    bit: MOUSE_LEFT,
                    down,
                });
            }
        }
        2 => {
            if !captured_here {
                push_forwarded(ForwardedInput::MouseButton {
                    monitor,
                    cx,
                    cy,
                    bit: MOUSE_MIDDLE,
                    down,
                });
            }
        }
        3 => {
            if captured_here {
                crate::unix::input::push_button(false, down);
            } else {
                push_forwarded(ForwardedInput::MouseButton {
                    monitor,
                    cx,
                    cy,
                    bit: MOUSE_RIGHT,
                    down,
                });
            }
        }
        4 if down => {
            if captured_here {
                crate::unix::input::push_wheel(1.0);
            } else {
                push_forwarded(ForwardedInput::MouseWheel {
                    monitor,
                    cx,
                    cy,
                    delta: 120,
                });
            }
        }
        5 if down => {
            if captured_here {
                crate::unix::input::push_wheel(-1.0);
            } else {
                push_forwarded(ForwardedInput::MouseWheel {
                    monitor,
                    cx,
                    cy,
                    delta: -120,
                });
            }
        }
        8 => {
            if !captured_here {
                push_forwarded(ForwardedInput::MouseButton {
                    monitor,
                    cx,
                    cy,
                    bit: MOUSE_X1,
                    down,
                });
            }
        }
        9 if !captured_here => {
            push_forwarded(ForwardedInput::MouseButton {
                monitor,
                cx,
                cy,
                bit: MOUSE_X2,
                down,
            });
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
    let (ox, oy) = shared.cached_origin();
    let (abs_x, abs_y) = (ox.saturating_add(ev.x), oy.saturating_add(ev.y));
    crate::unix::input::record_cursor_pos_on(monitor, abs_x, abs_y);
    let captured_here = crate::unix::input::is_captured_on(monitor);
    if captured_here {
        crate::unix::input::push_pos_on(monitor, abs_x, abs_y);
    } else {
        push_forwarded(ForwardedInput::MouseMove {
            monitor,
            cx: ev.x,
            cy: ev.y,
            dx,
            dy,
        });
    }
}

fn handle_focus_out(
    xwin: &X11Win,
    ev: &XFocusChangeEvent,
    overlay_open: bool,
    track: &mut InputTrack,
) {
    if should_ignore_focus_out_mode(ev.mode) {
        return;
    }
    let mut focus_win: Window = 0;
    let peer_focused = xwin.x.get_input_focus.is_some_and(|get_focus| {
        let mut revert: c_int = 0;
        // SAFETY: `xwin.dpy` is an open X11 display and `focus_win`/`revert` are valid stack locals.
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
        && track
            .last_raise
            .is_none_or(|t| t.elapsed() >= Duration::from_millis(100))
    {
        // A child Proton/Wine game window stole focus/stacking (including containers
        // with namespace-local `_NET_WM_PID` under Gamescope): raise PeerParty's
        // compositor back above it.
        xwin.reclaim_stacking(false, None, xwin.in_gs || overlay_open);
        track.last_raise = Some(Instant::now());
    }
}

pub(super) fn pump_events(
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
    loop {
        // SAFETY: `xwin.dpy` is an open X11 display owned by this window thread.
        let pending = unsafe { (xwin.x.pending)(xwin.dpy) };
        if pending <= 0 {
            break;
        }
        // SAFETY: `xwin.dpy` is open and `event` is a 24-`c_long` XEvent buffer.
        unsafe { (xwin.x.next_event)(xwin.dpy, event) };
        let kind = event.first().copied().unwrap_or(0) as c_int;
        match kind {
            CONFIGURE_NOTIFY => {
                // SAFETY: `kind == CONFIGURE_NOTIFY`, and `XConfigureEvent` fits in `[c_long; 24]`.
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
                    // SAFETY: `kind == MAP_NOTIFY`, and `XMapEvent` fits in `[c_long; 24]`.
                    let ev = unsafe { &*(event.as_ptr().cast::<XMapEvent>()) };
                    if ev.window != xwin.win {
                        crate::x11::common::snapshot_session_pids_into(
                            &mut track.session_pids_scratch,
                        );
                        // SAFETY: `xwin.dpy`, `xwin.win`, and `gs` are valid for the live X11 connection.
                        let demoted = unsafe {
                            demote_gamescope_child_window(
                                xwin.x,
                                xwin.dpy,
                                ev.window,
                                gs,
                                &track.session_pids_scratch,
                                (xwin.win, xwin.self_pid_u32, true),
                            )
                        };
                        if demoted {
                            // SAFETY: `xwin.dpy`, `xwin.root_win`, `xwin.win`, and atoms are valid for this display.
                            unsafe {
                                raise_compositor_window(
                                    xwin.x,
                                    xwin.dpy,
                                    xwin.root_win,
                                    RaiseCompositorRequest {
                                        win: xwin.win,
                                        net_active_window: xwin.net_active_window,
                                        net_wm_state: xwin.net_wm_state,
                                        above: xwin.above_atom,
                                        in_gs: xwin.in_gs,
                                        reclaim_focus: true,
                                    },
                                );
                            }
                            track.last_raise = Some(Instant::now());
                        }
                    }
                }
            }
            CLIENT_MESSAGE => {
                // SAFETY: `kind == CLIENT_MESSAGE`, and `XClientMessageEvent` fits in `[c_long; 24]`.
                let ev = unsafe { &*(event.as_ptr().cast::<XClientMessageEvent>()) };
                if ev.data.first().copied().unwrap_or(0) as Atom == xwin.delete {
                    shared.close.store(true, Ordering::Release);
                }
            }
            KEY_PRESS | KEY_RELEASE => {
                if let Some(lookup) = xwin.x.lookup_keysym {
                    // SAFETY: `event` holds a valid `XKeyEvent` from `XNextEvent`.
                    let sym = unsafe { lookup(event, 0) };
                    if let Some(vk) = keysym_to_vk(sym) {
                        let down = kind == KEY_PRESS;
                        let captured_here = crate::unix::input::push_key_on(monitor, vk, down);
                        if !captured_here && vk <= 0xFF {
                            push_forwarded(ForwardedInput::Key {
                                monitor,
                                vk: vk as u8,
                                down,
                            });
                        }
                    }
                }
            }
            BUTTON_PRESS | BUTTON_RELEASE => {
                // SAFETY: `kind` is button press/release, and `XButtonEvent` fits in `[c_long; 24]`.
                let ev = unsafe { &*(event.as_ptr().cast::<XButtonEvent>()) };
                handle_button_event(shared, monitor, ev, kind == BUTTON_PRESS, track);
            }
            MOTION_NOTIFY => {
                // SAFETY: `kind == MOTION_NOTIFY`, and `XMotionEvent` fits in `[c_long; 24]`.
                let ev = unsafe { &*(event.as_ptr().cast::<XMotionEvent>()) };
                handle_motion_event(shared, monitor, ev, track);
            }
            LEAVE_NOTIFY => {
                track.last_ptr = None;
            }
            FOCUS_IN => {
                // SAFETY: `kind == FOCUS_IN`, and `XFocusChangeEvent` fits in `[c_long; 24]`.
                let ev = unsafe { &*(event.as_ptr().cast::<XFocusChangeEvent>()) };
                if !should_ignore_focus_in(ev.mode, ev.detail) {
                    PEER_FOCUSED.store(true, Ordering::Release);
                }
            }
            FOCUS_OUT => {
                // SAFETY: `kind == FOCUS_OUT`, and `XFocusChangeEvent` fits in `[c_long; 24]`.
                let ev = unsafe { &*(event.as_ptr().cast::<XFocusChangeEvent>()) };
                handle_focus_out(xwin, ev, overlay_open, track);
            }
            VISIBILITY_NOTIFY => {
                // SAFETY: `kind == VISIBILITY_NOTIFY`, and `XVisibilityEvent` fits in `[c_long; 24]`.
                let ev = unsafe { &*(event.as_ptr().cast::<XVisibilityEvent>()) };
                if ev.state != VISIBILITY_UNOBSCURED
                    && should_reclaim_stacking(
                        xwin.in_gs,
                        overlay_open,
                        PEER_FOCUSED.load(Ordering::Acquire),
                    )
                    && track
                        .last_raise
                        .is_none_or(|t| t.elapsed() >= Duration::from_millis(100))
                {
                    xwin.reclaim_stacking(false, None, xwin.in_gs || overlay_open);
                    track.last_raise = Some(Instant::now());
                }
            }
            _ => {}
        }
    }
    if need_translate && let Some(translate) = xwin.x.translate_coordinates {
        let mut rx: c_int = 0;
        let mut ry: c_int = 0;
        let mut child: Window = 0;
        // SAFETY: `xwin.dpy`, `xwin.win`, and `xwin.root_win` are valid; output pointers are stack locals.
        let ok = unsafe {
            translate(
                xwin.dpy,
                xwin.win,
                xwin.root_win,
                0,
                0,
                &mut rx,
                &mut ry,
                &mut child,
            )
        };
        if ok != 0 {
            configure_pos = Some((rx, ry));
        }
    }
    if let Some((nx, ny)) = configure_pos {
        update_bounds_origin(shared, nx, ny);
    }
    resize
}
