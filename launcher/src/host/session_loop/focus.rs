use std::time::Instant;

use peerparty_protocol::ipc::HostMsg;

use super::super::*;

impl SessionHost {
    /// Per-pane compositor window handles (one per instance slot), so each pane carries
    /// its own monitor's compositor HWND even when unfocused or while a UI layer is open.
    pub(in super::super) fn pane_compositor_hwnds(&self) -> Vec<u64> {
        let Some(c) = self.compositor.as_ref() else {
            return Vec::new();
        };
        (0..self.instances.len())
            .map(|i| c.hwnd_for_pane(i))
            .collect()
    }

    /// Fills `self.scratch.pane_hwnds` with per-pane compositor window handles without allocating.
    pub(super) fn fill_pane_compositor_hwnds(&mut self) {
        self.scratch.pane_hwnds.clear();
        let Some(c) = self.compositor.as_ref() else {
            return;
        };
        for i in 0..self.instances.len() {
            self.scratch.pane_hwnds.push(c.hwnd_for_pane(i));
        }
    }

    /// Screen-space pane projection of `focus` (with live-OS-pointer flag and foreground
    /// status), for in-process hardware `GetCursorPos` and one-shot `SetCursorPos` warps.
    pub(in super::super) fn focus_pane_projection(
        &self,
        focus: Option<usize>,
        front: bool,
    ) -> peerparty_protocol::input_shm::PaneProjection {
        let Some(c) = self.compositor.as_ref() else {
            return peerparty_protocol::input_shm::PaneProjection::default();
        };
        let overlay_open = self.pane_blocked_by_ui(*self.focus);
        let hwnd = focus.map_or_else(|| c.hwnd(), |f| c.hwnd_for_pane(f));
        let comp_front = front
            && !overlay_open
            && !*self.routing.kbm_off
            && hwnd != 0
            && desktop::in_front(std::process::id());
        match focus {
            // Live in-process OS cursor projection requires native Win32 cursor coordinates;
            // under Linux/Wine the compositor projects X11/Wayland coordinates into SHM and
            // forwards `WM_MOUSEMOVE` directly.
            Some(f) => c.pane_projection(f, cfg!(windows), comp_front),
            None => peerparty_protocol::input_shm::PaneProjection {
                compositor_hwnd: hwnd,
                ..Default::default()
            },
        }
    }

    /// The focused copy.
    pub(in super::super) fn cur(&self) -> &InstanceConn {
        &self.instances[*self.focus]
    }

    /// Whether some copy's overlay is open.
    pub(in super::super) fn any_open(&self) -> bool {
        self.overlay.any_open()
    }

    /// The copy in front: while a session's window is in front, the copy in its focused
    /// pane; otherwise the copy whose own window is in front.
    pub(in super::super) fn front_copy(&self) -> Option<usize> {
        if let Some(c) = self.compositor.as_ref().filter(|c| c.hwnd() != 0)
            && desktop::in_front(std::process::id())
        {
            let i = c.focused();
            if self.instances.get(i).is_some_and(|i| !i.is_gone()) {
                return Some(i);
            }
        }
        self.instances.iter().position(|i| i.in_front())
    }

    /// Whether the game is on screen: the focused copy is the one in front (a session's
    /// other copies are on screen with it, in their panes).
    pub(in super::super) fn in_front(&self) -> bool {
        self.front_copy() == Some(*self.focus)
    }

    /// Each copy's window: in front as it opened, or since (`Front`). A split-screen
    /// session's only; a copy alone follows the front as before.
    pub(in super::super) fn note_fronts(&mut self) {
        if self.compositor.is_none() || self.instances.len() <= 1 {
            return;
        }
        let fg = desktop::foreground().pid;
        for k in 0..self.instances.len() {
            let inst = &mut self.instances[k];
            if inst.is_gone() {
                continue;
            }
            let was = inst.front;
            inst.front = was.next(inst.pid == fg);
            if inst.front == instance::Front::Opened
                && was == instance::Front::Never
                && k != *self.focus
            {
                let text = format!(
                    "session: player {}'s window came to the front as it opened: the keyboard and mouse stay with player {} (click a pane, or Ctrl+Alt+1-4, to move them)",
                    k + 1,
                    *self.focus + 1
                );
                inst.send(&HostMsg::Note { text: text.clone() });
                self.instances[*self.focus].send(&HostMsg::Note { text });
            }
        }
    }

    /// Copy `i`'s window is in front only because it just opened (`Front::Opened`).
    pub(in super::super) fn opened_in_front(&self, i: usize) -> bool {
        self.instances
            .get(i)
            .is_some_and(|c| c.in_front() && c.front == instance::Front::Opened)
    }

    /// The PC's keyboard and mouse go to copy `i` (and its overlay) from now on.
    pub(in super::super) fn set_focus(&mut self, i: usize) {
        self.set_focus_inner(i, true);
    }

    pub(in super::super) fn set_focus_inner(&mut self, i: usize, activate: bool) {
        if i >= self.instances.len() || i == *self.focus {
            return;
        }
        let prev = *self.focus;
        self.focus.set(i);
        if let Some(exe) = crate::platform::process_exe(self.instances[i].pid) {
            self.firewall.watcher.set_exe(exe);
        }
        if let Some(c) = self.compositor.as_mut() {
            c.focus_pane(i);
            if activate {
                c.activate_pane(i, &self.instances);
            }
        }
        self.routing.pointer_to_focus = true;
        self.update_capture();
        if self.instances.len() > 1 {
            let text = format!(
                "session: keyboard and mouse focus moved from player {} to player {}",
                prev + 1,
                i + 1
            );
            self.instances[i].send(&HostMsg::Note { text });
        }
    }

    /// True if any running, non-WatchOnly instance is not blocked by an open UI layer
    /// and receives keyboard or mouse input (either pinned KBM or shared KBM on `focus`).
    pub(in super::super) fn has_unblocked_kbm_instance(&self) -> bool {
        if *self.routing.kbm_off {
            return false;
        }
        self.routing.profiles.iter().enumerate().any(|(i, p)| {
            !self.instances.get(i).is_some_and(|inst| inst.is_gone())
                && p.mode != InstanceInputMode::WatchOnly
                && !self.pane_blocked_by_ui(i)
                && (p.has_pinned_kbm()
                    || (i == *self.focus
                        && (p.keyboard == KbmDeviceBinding::Shared
                            || p.mouse == KbmDeviceBinding::Shared)))
        })
    }

    /// True if any running, unblocked instance on a monitor *other* than the one hosting
    /// the active overlay / `ShellUi` has a pinned keyboard or pinned mouse.
    ///
    /// Win32 tradeoff: `WH_KEYBOARD_LL` and `WH_MOUSE_LL` are device-blind (`KBDLLHOOKSTRUCT`
    /// and `MSLLHOOKSTRUCT` carry no `hDevice`), so returning `1` from `WH_KEYBOARD_LL` drops
    /// key events before Windows ever dispatches `WM_INPUT` to `input_hub/raw.rs`. Leaving
    /// low-level capture off while another monitor has an active pinned KBM keeps that
    /// monitor's pinned keyboard and mouse live via Raw Input; the open UI on the blocked
    /// monitor stays controllable via both its monitor-scoped gamepad and local compositor
    /// `WM_*` fallback events (`set_local_fallback_monitor`), while the blocked monitor's own
    /// panes stay isolated via `pane_blocked_by_ui`.
    pub(in super::super) fn other_monitor_has_unblocked_pinned_kbm(&self) -> bool {
        // Only Win32's global WH_KEYBOARD_LL/WH_MOUSE_LL hooks swallow WM_INPUT across
        // monitors; Unix X11 capture is already scoped per-monitor via `set_capture_monitor`.
        if !cfg!(windows) {
            return false;
        }
        let Some(c) = self.compositor.as_ref() else {
            return false;
        };
        if c.monitors().len() <= 1 {
            return false;
        }
        let max_mon = c.monitors().len().saturating_sub(1);
        let ui_mon = if self.shell.ui.is_visible() {
            Some(self.shell.monitor.unwrap_or(0).min(max_mon))
        } else if self.layout_studio.active {
            Some(self.layout_studio.active_monitor.min(max_mon))
        } else if self.overlay.is_open(*self.focus) {
            Some(c.pane_monitor(*self.focus))
        } else {
            None
        };
        let Some(ui_mon) = ui_mon else { return false };
        self.routing.profiles.iter().enumerate().any(|(i, p)| {
            !self.instances.get(i).is_some_and(|inst| inst.is_gone())
                && p.mode != InstanceInputMode::WatchOnly
                && !self.pane_blocked_by_ui(i)
                && c.pane_monitor(i) != ui_mon
                && p.has_pinned_kbm()
        })
    }

    /// The keyboard and mouse are taken from the games while the focused copy's overlay
    /// or Layout Studio is open (and neither Game Bar nor a foreground popup is over it);
    /// another copy's open overlay is worked with its player's controller alone.
    pub(in super::super) fn update_capture(&self) {
        let overlay = self.overlay.panes[*self.focus].visible;
        let shell = self.shell_active() && !self.shell.unfocused;
        let avoid_swallow = self.other_monitor_has_unblocked_pinned_kbm();
        let max_mon = self
            .compositor
            .as_ref()
            .map_or(0, |c| c.monitors().len().saturating_sub(1));
        let target_mon = if self.shell.ui.is_visible() && !self.shell.unfocused {
            Some(self.shell.monitor.unwrap_or(0).min(max_mon))
        } else if self.layout_studio.active && !self.shell.unfocused {
            Some(self.layout_studio.active_monitor.min(max_mon))
        } else if overlay {
            self.compositor
                .as_ref()
                .map(|c| c.pane_monitor(*self.focus))
        } else {
            None
        };
        let ui_wants_capture = (overlay || shell) && !self.overlay.any_system_overlay();
        let want_capture = ui_wants_capture && !avoid_swallow;
        #[cfg(unix)]
        if want_capture {
            input::set_capture_monitor(target_mon);
        }
        #[cfg(windows)]
        input::set_local_fallback_monitor(if ui_wants_capture && avoid_swallow {
            target_mon
        } else {
            None
        });
        input::capture(want_capture);
        #[cfg(unix)]
        if want_capture && self.pane_blocked_by_ui(*self.focus) {
            crate::host::input_hub::linux_raw::release_x11_fallback();
        }
    }

    /// Releases or restores low-level input capture while the Unified Shell stays visible
    /// underneath a foreground popup (e.g. a startup dialog during launch).
    pub(in super::super) fn set_shell_unfocused(&mut self, unfocused: bool) {
        if self.shell.unfocused == unfocused {
            return;
        }
        self.shell.unfocused = unfocused;
        if !unfocused {
            let _ = input::take();
            let shell_mon = self.shell.monitor.unwrap_or(0);
            let pad_btns = self.shell_pad(shell_mon).buttons;
            self.shell.ui.sync_pad_held(pad_btns);
            if let Some(mon_bounds) = self.compositor.as_ref().filter(|c| c.hwnd() != 0).map(|c| {
                c.monitors()
                    .get(shell_mon)
                    .copied()
                    .unwrap_or_else(|| c.bounds())
            }) {
                self.shell.ui.sync_cursor_rel(
                    (mon_bounds.width, mon_bounds.height),
                    current_cursor_rel_to(mon_bounds),
                );
            }
        }
        self.update_capture();
    }

    /// Where the overlay or a toast goes for copy `i`: copy `i`'s pane of a session's
    /// window, else copy `i`'s own window.
    pub(in super::super) fn pane_rect(&mut self, i: usize) -> Option<Rect> {
        if let Some(c) = self.compositor.as_ref().filter(|c| c.hwnd() != 0) {
            let b = c.pane_bounds(i);
            let p = c
                .display_panes()
                .get(i)
                .copied()
                .filter(|p| p.width > 100 && p.height > 100)?;
            let (w, h) = (
                i32::try_from(p.width).unwrap_or(i32::MAX),
                i32::try_from(p.height).unwrap_or(i32::MAX),
            );
            let (left, top) = (b.x.saturating_add(p.x), b.y.saturating_add(p.y));
            return Some(Rect {
                left,
                top,
                right: left.saturating_add(w),
                bottom: top.saturating_add(h),
            });
        }
        self.instances.get_mut(i)?.game_rect()
    }

    /// The focused copy's pane or window.
    pub(in super::super) fn game_rect(&mut self) -> Option<Rect> {
        self.pane_rect(*self.focus)
    }

    /// Every overlay draws its next frame whole (the panes moved or changed size).
    pub(in super::super) fn redraw_all(&mut self) {
        self.overlay.redraw_all();
    }

    /// An open overlay on a pane the session's window doesn't show now (another pane is
    /// zoomed) closes: left open, it would hold its player's controller and keep showing
    /// over the zoomed pane.
    pub(in super::super) fn close_hidden_overlays(&mut self) {
        let Some(c) = self.compositor.as_ref() else {
            return;
        };
        let shown = c.display_panes();
        for i in 0..self.overlay.panes.len() {
            let hidden = shown
                .get(i)
                .is_none_or(|p| p.width <= 100 || p.height <= 100);
            if hidden && self.overlay.panes[i].visible {
                self.instances[i].send(&HostMsg::Note {
                    text: format!(
                        "overlay: closed: player {}'s pane isn't shown (another pane is zoomed)",
                        i + 1
                    ),
                });
                self.hide(i);
            }
        }
    }

    /// The size of copy `i`'s overlay canvas over `r` (its pane on screen): the game's
    /// frames' when it's drawn inside them (the session's window shows them scaled into
    /// the pane, letterboxed), else the pane's.
    pub(in super::super) fn canvas_size(&self, i: usize, r: &Rect) -> (usize, usize) {
        let pane = (
            usize::try_from(r.right - r.left).unwrap_or(0),
            usize::try_from(r.bottom - r.top).unwrap_or(0),
        );
        #[cfg(unix)]
        if self.uses_unix_compositor_overlay(i) {
            return pane;
        }
        if !self.use_ingame_for(i) {
            return pane;
        }
        match self.instances[i]
            .viewport
            .as_ref()
            .filter(|v| v.width > 100 && v.height > 100)
        {
            Some(v) => (v.width as usize, v.height as usize),
            None => pane,
        }
    }

    /// The controller kind whose button pictures copy `i`'s overlay shows: its own
    /// player's controller in a split-screen session, else the one last used.
    pub(in super::super) fn pane_styles(&mut self) -> Vec<pad::Style> {
        let pads = self.input.pads();
        let last = pads.style;
        if self.compositor.is_none() || self.instances.len() <= 1 {
            return vec![last; self.overlay.panes.len()];
        }
        let seats = pads.seat_info();
        (0..self.overlay.panes.len())
            .map(|i| {
                self.routing
                    .seat_map
                    .get(i)
                    .and_then(|ports| {
                        ports
                            .iter()
                            .find_map(|&flat| seats.get(flat).and_then(|s| s.as_ref()))
                    })
                    .map_or(last, |s| s.style)
            })
            .collect()
    }

    /// The buttons down when copy `i`'s overlay closed: once they're up, the game gets
    /// its controllers back. While it's open, the ones down when it opened: once they're
    /// up, the game's HID controllers are held at a report with them up.
    pub(in super::super) fn release_pads(&mut self, i: usize) {
        let Some(since) = self.overlay.panes[i].nav.pads_held else {
            return;
        };
        if pads_let_go(self.pane_pad(i), since, Instant::now()) {
            self.overlay.panes[i].nav.pads_held = None;
            self.instances[i].send(&HostMsg::PadsHeld { on: false });
        }
    }
}
