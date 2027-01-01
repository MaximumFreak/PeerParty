use std::time::{Duration, Instant};

use peerparty_protocol::ipc::HostMsg;

use super::*;
use peerparty_display::desktop;

impl SessionHost {
    pub(super) fn poll_system_overlays(
        &mut self,
        front: bool,
    ) -> (Option<desktop::Foreground>, bool, bool, bool) {
        // Game Bar opens over the whole screen: when `ShellUi` is open, scope the check to
        // `shell_monitor` so Game Bar on another monitor doesn't pause `ShellUi`; otherwise
        // check every active session monitor. Also detect when Game Bar itself took Win32
        // foreground over `ShellUi`/Studio (`!front`) so `under_gamebar` stays steady
        // instead of toggling false -> true every tick.
        let fg_for_shell = (!front && self.shell_active()).then(desktop::foreground);
        let fg_is_gamebar = fg_for_shell.as_ref().is_some_and(|f| is_gamebar_pid(f.pid));
        let gamebar = if fg_is_gamebar {
            true
        } else if !front {
            false
        } else if let Some(c) = self.compositor.as_ref().filter(|c| c.hwnd() != 0) {
            let to_rect = |b: MonitorBounds| {
                let (w, h) = (
                    i32::try_from(b.width).unwrap_or(i32::MAX),
                    i32::try_from(b.height).unwrap_or(i32::MAX),
                );
                Rect {
                    left: b.x,
                    top: b.y,
                    right: b.x.saturating_add(w),
                    bottom: b.y.saturating_add(h),
                }
            };
            if self.shell_active() {
                let mon = if self.shell.ui.is_visible() {
                    self.shell.monitor.unwrap_or(0)
                } else {
                    self.shell.studio.active_monitor
                };
                let b = c.monitors().get(mon).copied().unwrap_or_else(|| c.bounds());
                self.overlay.gamebar.open(Some(to_rect(b)))
            } else {
                #[cfg(windows)]
                {
                    let monitors = c.monitors();
                    if monitors.len() <= 8 {
                        let mut buf = [Rect {
                            left: 0,
                            top: 0,
                            right: 0,
                            bottom: 0,
                        }; 8];
                        let n = monitors.len();
                        for (dst, src) in buf.iter_mut().zip(monitors.iter().copied()) {
                            *dst = to_rect(src);
                        }
                        self.overlay.gamebar.open_any(buf.get(..n).unwrap_or(&[]))
                    } else {
                        let rects: Vec<Rect> = monitors.iter().copied().map(to_rect).collect();
                        self.overlay.gamebar.open_any(&rects)
                    }
                }
                #[cfg(not(windows))]
                {
                    c.monitors()
                        .iter()
                        .copied()
                        .any(|b| self.overlay.gamebar.open(Some(to_rect(b))))
                }
            }
        } else {
            let rect = self.game_rect();
            self.overlay.gamebar.open(rect)
        };
        if gamebar != self.overlay.under_gamebar {
            self.overlay.under_gamebar = gamebar;
            session_overlay::lifecycle::gamebar_changed(self, gamebar);
        }
        let steam_overlay = platform::is_steam_overlay_active();
        if steam_overlay != self.overlay.under_steam_overlay {
            self.overlay.under_steam_overlay = steam_overlay;
            session_overlay::lifecycle::steam_overlay_changed(self, steam_overlay);
        }
        (
            fg_for_shell,
            fg_is_gamebar,
            gamebar,
            gamebar || steam_overlay,
        )
    }

    pub(super) fn tick_pane_overlays(&mut self, front: bool, sys_overlay: bool) {
        for i in 0..self.overlay.panes.len() {
            if !self.overlay.panes.get(i).is_some_and(|p| p.visible) {
                continue;
            }
            if !front {
                self.hide(i);
            } else if self
                .instances
                .get(i)
                .is_some_and(|inst| inst.unseen.too_long(inst.ingame, Instant::now()))
            {
                if let Some(inst) = self.instances.get_mut(i) {
                    inst.send(&HostMsg::Note {
                        text: "overlay: closed again: it was to be drawn inside the game's frames (the game is fullscreen, or drawing is set to in-game) and the game's graphics API isn't one PeerParty draws into".into(),
                    });
                }
                self.hide(i);
                if let Some(pane) = self.overlay.panes.get_mut(i) {
                    pane.overlay.toast(
                        peerparty_rt::t!("toast.cant_draw"),
                        peerparty_rt::t!("toast.cant_draw_detail"),
                    );
                }
            } else if sys_overlay {
                let pad = self.pane_pad(i);
                if let Some(pane) = self.overlay.panes.get_mut(i) {
                    let nav = &mut pane.nav;
                    nav.pad_prev = pad;
                    nav.repeat.reset();
                }
            } else {
                session_overlay::render::frame_open(self, i);
            }
        }
    }

    pub(super) fn tick_shell_and_studio(
        &mut self,
        shell_front: bool,
        fg_for_shell: Option<desktop::Foreground>,
        fg_is_gamebar: bool,
        sys_overlay: bool,
    ) {
        if self.shell.ui.is_visible() {
            let fg = if !shell_front {
                fg_for_shell.or_else(|| Some(desktop::foreground()))
            } else {
                None
            };
            let fg_is_gamebar = fg_is_gamebar || fg.as_ref().is_some_and(|f| is_gamebar_pid(f.pid));
            let guide_grace = self
                .shell
                .opened_by_guide_at
                .is_some_and(|t| t.elapsed() < Duration::from_millis(600));
            if sys_overlay || fg_is_gamebar {
                let pad_btns = self.shell_pad(self.shell.monitor.unwrap_or(0)).buttons;
                self.shell.ui.sync_pad_held(pad_btns);
            } else if !shell_front
                && (guide_grace
                    || self.shell.ui.is_auto_zoom_pending()
                    || self.lifecycle.close.is_closing())
            {
                self.set_shell_unfocused(true);
                let pad_btns = self.shell_pad(self.shell.monitor.unwrap_or(0)).buttons;
                self.shell.ui.sync_pad_held(pad_btns);
                if self.shell.ui.is_auto_zoom_pending() || self.lifecycle.close.is_closing() {
                    session_shell::frame_shell(self, false);
                }
            } else if !shell_front {
                let who = fg
                    .map(|f| format!("{} (pid {})", fg_process_label(f.pid, f.none), f.pid))
                    .unwrap_or_else(|| "unknown".into());
                session_shell::finish_shell_close(self, &format!("lost foreground to {who}"));
            } else {
                self.set_shell_unfocused(false);
                if !self.input.pads.homes.is_empty() {
                    peerparty_rt::logging::shell_note(
                        "shell: Home/Guide pressed while open (ignored — Guide only opens, never closes)",
                    );
                }
                session_shell::frame_shell(self, true);
            }
        } else if self.shell.studio.active {
            let fg_is_gamebar = fg_is_gamebar
                || (!shell_front
                    && fg_for_shell.is_none()
                    && is_gamebar_pid(desktop::foreground().pid));
            if sys_overlay || fg_is_gamebar {
                let pad_btns = self.shell_pad(self.shell.studio.active_monitor).buttons;
                self.shell.studio.sync_pad_held(pad_btns);
            } else if !shell_front {
                session_shell::close_layout_studio(self);
            } else {
                session_shell::frame_studio(self);
            }
        }
    }

    pub(super) fn sync_hotkeys_and_open(
        &mut self,
        front: bool,
        gamebar: bool,
        sys_overlay: bool,
        focus_just_closed: bool,
    ) {
        let multi_mon = self
            .compositor
            .as_ref()
            .is_some_and(|c| c.monitors().len() > 1);
        let hotkeys = self
            .overlay
            .hotkeys(&self.prefs, *self.focus, self.compositor.is_some());
        let (claimed_buf, claimed_len) = active_hotkeys(self.prefs.overlay, hotkeys);
        let claimed_hotkeys = claimed_buf.get(..claimed_len).unwrap_or(&[]);
        for (i, pane) in self.overlay.panes.iter_mut().enumerate() {
            if pane.sent_hotkeys.as_deref() != Some(claimed_hotkeys) {
                let vks = claimed_hotkeys.to_vec();
                if let Some(inst) = self.instances.get_mut(i) {
                    inst.send(&HostMsg::Hotkeys { vks: vks.clone() });
                }
                pane.sent_hotkeys = Some(vks);
            }
        }
        if front && self.prefs.overlay && !sys_overlay && (!self.shell_active() || multi_mon) {
            if !self.shell_active() {
                input::watch_hotkeys(claimed_hotkeys);
            } else {
                input::watch_hotkeys(&[]);
            }
            if focus_just_closed {
                let _ = input::take_hotkey();
                self.overlay.latch_open_keys();
            } else {
                session_overlay::lifecycle::check_open(self);
            }
        } else {
            input::watch_hotkeys(&[]);
            if !self.shell_active() {
                let focus_idx = *self.focus;
                let now = Instant::now();
                let check_pads = session_ipc::should_log_pads(
                    &self.input.pads_logged,
                    self.input.pads_log_dirty,
                    self.input.pads_log_at,
                    now,
                );
                if let Some(cur) = self.instances.get(focus_idx) {
                    let scanned = session_ipc::why_not_open(session_ipc::WhyNotOpenCtx {
                        overlay: &mut self.overlay,
                        front,
                        gamebar,
                        prefs: &self.prefs,
                        focus: focus_idx,
                        has_compositor: self.compositor.is_some(),
                        pads: &self.input.pads,
                        input: &mut self.input.hub,
                        pads_logged: &mut self.input.pads_logged,
                        check_pads,
                        cur,
                    });
                    if scanned {
                        self.input.pads_log_dirty = false;
                        self.input.pads_log_at = Some(now);
                    }
                }
            }
            self.input.hub.pads().hold_home();
            self.overlay.latch_open_keys();
        }
    }

    /// Which copies' controllers are held at rest (`scratch.pads_held`). A copy alone in its
    /// session is told it keeps the focus, so it would go on reading them behind another
    /// window, another copy's session included; split screen's players do play on.
    pub(super) fn fill_pads_held(&mut self, front: bool) {
        let away = self.shell.ui.single_copy() && !front;
        self.scratch.pads_held.clear();
        self.scratch.pads_held.extend(
            self.overlay
                .panes
                .iter()
                .map(|p| away || (!p.visible && p.nav.pads_held.is_some())),
        );
    }

    pub(super) fn publish_tick_input(&mut self, front: bool, kbm_synced: bool) {
        self.scratch.open.clear();
        for i in 0..self.overlay.panes.len() {
            self.scratch.open.push(self.pane_blocked_by_ui(i));
        }
        self.fill_pads_held(front);
        let focus = self.compositor.as_ref().map(|_| *self.focus).filter(|_| {
            front && !*self.input.routing.kbm_off && !self.pane_blocked_by_ui(*self.focus)
        });
        let virtual_cursors = self.multi_mouse_active();
        let focus_cursor = if virtual_cursors {
            None
        } else {
            self.compositor
                .as_ref()
                .and_then(|c| c.cursor_screen(*self.focus))
        };
        let focus_pane = self.focus_pane_projection(focus, front);
        if !kbm_synced {
            focus::fill_pane_compositor_hwnds(
                &mut self.scratch.pane_hwnds,
                self.compositor.as_ref(),
                self.instances.len(),
            );
            self.sync_direct_routing(front);
            let remote_ov = self
                .companion
                .remote_overlay(self.compositor.as_ref(), &self.instances);
            self.input.hub.set_remote_overlay(remote_ov);
        }
        self.input.hub.publish_session_profiles(
            &mut self.instances,
            &self.input.routing.profiles,
            &self.input.routing.seat_map,
            (&self.scratch.open, &self.scratch.pads_held),
            virtual_cursors,
            (focus, focus_cursor, focus_pane, &self.scratch.pane_hwnds),
        );
        self.companion.poll_game_rumble(
            self.compositor.as_ref(),
            &mut self.instances,
            &self.scratch.open,
        );
        if let Some(c) = self.compositor.as_ref() {
            let _ = c.take_cursor_dirty();
        }
    }
}
