use std::time::{Duration, Instant};

use eframe::egui;
use peerparty_protocol::ipc::HostMsg;

use super::super::*;

impl SessionHost {
    /// Opening hotkeys and buttons while the game is in front, for each overlay that's
    /// closed: the keyboard's hotkeys open the focused copy's, a controller's Home or
    /// chord the overlay of the copy it plays.
    pub(in super::super) fn collect_open_triggers(&mut self) -> Vec<(usize, String, bool, bool)> {
        self.overlay.nav.diag_keys = [true; 4];
        self.overlay.nav.diag_home = true;
        // (copy, what opened it, Home / Guide did, triggered by global KBM hotkey)
        let mut opens: Vec<(usize, String, bool, bool)> = Vec::new();
        if self.shell_active() {
            // While `ShellUi` or `LayoutStudio` owns the shared keyboard, ignore global
            // KBM opening hotkeys (e.g. `Shift+Tab` closing the shell) and hold the edge
            // latches high so releasing them after close cannot trigger a rising edge.
            let _ = input::take_hotkey();
            self.overlay.latch_open_keys();
        } else {
            let shift = down(VK_SHIFT);
            let keys = self.hotkeys();
            // Taken from the game by the keyboard hook (which keeps it from the key state
            // read below), or seen by polling where there's no hook.
            let hit = input::take_hotkey();
            for (k, (on, vk)) in keys.iter().enumerate() {
                let d = down(*vk as i32);
                if *on && ((shift && d && !self.overlay.nav.keys_down[k]) || hit == Some(*vk)) {
                    opens.push((*self.focus, HOTKEY_NAMES[k].to_string(), false, true));
                }
                self.overlay.nav.keys_down[k] = d;
            }
        }
        if let Some(inst_idx) = self.input.take_overlay_hotkey_instance()
            && inst_idx < self.overlay.panes.len()
            && !opens.iter().any(|(i, _, _, _)| *i == inst_idx)
        {
            opens.push((inst_idx, "Shift+Tab".to_string(), false, false));
        }
        let styles = self.pane_styles();
        for (p, style) in self.overlay.panes.iter_mut().zip(styles) {
            p.overlay.style = style;
        }
        self.log_pads();
        if self.guide_opens() {
            let split = self.compositor.is_some() && self.instances.len() > 1;
            let homes: Vec<(Option<usize>, String, bool)> = self
                .pads
                .homes
                .iter()
                .map(|(k, name)| {
                    let seated = k
                        .and_then(|k| {
                            self.instance_for_flat_seat(k)
                                .map(|(inst, _)| inst)
                                .or_else(|| self.instance_for_pad(k))
                        })
                        .is_some();
                    (*k, name.clone(), split && seated)
                })
                .collect();
            let (homes, twins) =
                real_homes(homes, &mut self.overlay.nav.given_home_at, Instant::now());
            for name in twins {
                self.cur().send(&HostMsg::Note {
                    text: format!("overlay: Home / Guide on {name} came with another player's: the same controller seen twice, so it opens only theirs"),
                });
            }
            for (k, name) in homes {
                opens.push((
                    self.pane_for_pad(k),
                    format!("Home / Guide on {name}"),
                    true,
                    false,
                ));
            }
        }
        let chord = self.effective_chord();
        let chord_on = self.chord_opens();
        let chord_hold = if is_couch_session() {
            COUCH_CHORD_HOLD
        } else {
            CHORD_HOLD
        };
        for i in 0..self.overlay.panes.len() {
            if self.instances[i].is_gone() || self.overlay.panes[i].visible {
                continue;
            }
            let held = chord_on && self.pane_pad(i) & chord == chord;
            let nav = &mut self.overlay.panes[i].nav;
            match (held, nav.chord) {
                (true, ChordState::Idle) => {
                    nav.chord = ChordState::Holding {
                        since: Instant::now(),
                    }
                }
                (true, ChordState::Holding { since }) if since.elapsed() >= chord_hold => {
                    nav.chord = ChordState::Fired;
                    opens.push((i, format!("{} held", pad::names(chord)), false, false));
                }
                (false, _) => nav.chord = ChordState::Idle,
                _ => {}
            }
        }
        opens
    }

    pub(in super::super) fn check_open(&mut self) {
        // Steam Deck Quick Access ("...") button in Desktop Mode (never inside Gamescope,
        // where SteamOS owns "..."): single press opens/toggles the Performance tab.
        #[cfg(unix)]
        let qam_allowed = !crate::backend::linux::display::in_gamescope();
        #[cfg(not(unix))]
        let qam_allowed = false;
        let qam_held = qam_allowed
            && (self
                .pads
                .per
                .iter()
                .copied()
                .fold(self.pads.spare, |a, b| a | b)
                & pad::QUICK_ACCESS
                != 0);
        if qam_held
            && !self.overlay.nav.qam_down
            && self.compositor.as_ref().is_some_and(|c| c.hwnd() != 0)
        {
            self.overlay.nav.qam_down = true;
            self.open_shell_on(
                0,
                Some(*self.focus),
                shell_ui::ShellTab::Performance,
                "Quick Access (...) button",
                true,
                false,
            );
            return;
        }
        self.overlay.nav.qam_down = qam_held;

        let opens = self.collect_open_triggers();
        for (i, why, home, from_global_kbm) in opens {
            if let Some((target_mon, panes_on_mon)) =
                self.compositor.as_ref().filter(|c| c.hwnd() != 0).map(|c| {
                    let m = c.pane_monitor(i);
                    let count = (0..self.instances.len())
                        .filter(|&k| !self.instances[k].is_gone() && c.pane_monitor(k) == m)
                        .count();
                    (m, count)
                })
            {
                // Ignore triggers for panes on the monitor already hosting `ShellUi`.
                if self.shell_active() && self.shell.monitor == Some(target_mon) {
                    continue;
                }
                // Single-pane Monitor 0, global KBM hotkeys on Monitor 0, and SteamOS /
                // couch sessions on any monitor open the Full Unified Shell (`ShellUi`) on
                // `target_mon`; desktop secondary monitors and desktop multi-pane monitors
                // open the Per-Pane Compact Overlay so sibling monitors and panes stay unblocked.
                if let Some(shell_mon) = full_shell_monitor_on_trigger(
                    self.shell.ui.is_visible(),
                    target_mon,
                    panes_on_mon,
                    from_global_kbm,
                    is_couch_session(),
                ) {
                    self.open_shell_on(
                        shell_mon,
                        Some(i),
                        shell_ui::ShellTab::Players,
                        &why,
                        !home,
                        home,
                    );
                    break;
                }
                if self.overlay.panes[i].visible {
                    if !home {
                        self.hide(i);
                    }
                    continue;
                }
                if home && !self.prefs.guide_tip_shown {
                    self.overlay.panes[i].overlay.tip = Some(crate::t!("toast.gamebar_tip").into());
                    self.prefs.edit_if(|p| {
                        p.guide_tip_shown = true;
                        true
                    });
                    self.save_prefs();
                }
                let page = self.landing(i);
                self.show(i, page, false, &why);
                continue;
            }
            // Already open (Home only opens it), or opened by another way this tick.
            if self.overlay.panes[i].visible {
                continue;
            }
            if home && !self.prefs.guide_tip_shown {
                self.overlay.panes[i].overlay.tip = Some(crate::t!("toast.gamebar_tip").into());
                self.prefs.edit_if(|p| {
                    p.guide_tip_shown = true;
                    true
                });
                self.save_prefs();
            }
            let page = self.landing(i);
            self.show(i, page, false, &why);
        }
    }

    /// Game Bar's overlay opened or closed over the game. While it's open the keyboard,
    /// mouse and controller go to it; the overlays and Unified Shell stay open underneath
    /// (also when the same Guide press opened both) and take them back once Game Bar closes.
    pub(in super::super) fn gamebar_changed(&mut self, open: bool) {
        let text = if open {
            "overlay: Game Bar opened over the game; input goes to it"
        } else {
            "overlay: Game Bar closed"
        };
        crate::launch::shell_note(&format!(
            "{text} (shell_visible={})",
            self.shell.ui.is_visible()
        ));
        self.cur().send(&HostMsg::Note { text: text.into() });
        if open
            && self.shell.ui.is_visible()
            && self
                .shell
                .opened_by_guide_at
                .is_some_and(|t| t.elapsed() < Duration::from_secs(3))
        {
            self.shell.ui.show_gamebar_tip();
        }
        if !self.any_open() && !self.shell_active() {
            return;
        }
        self.update_capture();
        if !open {
            if self.shell.ui.is_visible() {
                let pad_btns = self.shell_pad(self.shell.monitor.unwrap_or(0)).buttons;
                self.shell.ui.sync_pad_held(pad_btns);
            }
            for i in 0..self.overlay.panes.len() {
                if self.overlay.panes[i].visible {
                    let pad = self.pane_pad(i);
                    let p = &mut self.overlay.panes[i];
                    p.nav.pad_prev = pad;
                    p.render.dirty = true;
                }
            }
        }
    }

    /// Gamescope's Steam system UI (Steam menu, Quick Access `...` menu, OSK, or Steam
    /// Home) opened or closed over the session. While open, all PeerParty UI and game
    /// inputs are paused; on close, any buttons still held (e.g. `B` closing the menu)
    /// are latched until released so they cannot act in PeerParty or the running games.
    pub(in super::super) fn steam_overlay_changed(&mut self, open: bool) {
        let text = if open {
            "overlay: SteamOS menu opened; pausing PeerParty input"
        } else {
            "overlay: SteamOS menu closed; resuming PeerParty input"
        };
        crate::launch::shell_note(&format!(
            "{text} (shell_visible={})",
            self.shell.ui.is_visible()
        ));
        self.update_capture();
        if !open {
            if self.shell.ui.is_visible() {
                let pad_btns = self.shell_pad(self.shell.monitor.unwrap_or(0)).buttons;
                self.shell.ui.sync_pad_held(pad_btns);
            }
            if self.layout_studio.active {
                let pad_btns = self.shell_pad(self.layout_studio.active_monitor).buttons;
                self.layout_studio.sync_pad_held(pad_btns);
            }
            for i in 0..self.overlay.panes.len() {
                let pad = self.pane_pad(i);
                if self.overlay.panes[i].visible {
                    let p = &mut self.overlay.panes[i];
                    p.nav.pad_prev = pad;
                    p.nav.repeat.reset();
                    p.render.dirty = true;
                } else if pad != 0 {
                    self.overlay.panes[i].nav.pads_held = Some(Instant::now());
                    self.instances[i].send(&HostMsg::PadsHeld { on: true });
                }
            }
        }
    }

    /// Opens copy `i`'s overlay on `page`. `why` goes into the game's log: what opened it.
    pub(in super::super) fn show(&mut self, i: usize, page: Page, invite_mode: bool, why: &str) {
        if !self.in_front() || self.instances[i].is_gone() {
            return;
        }
        // In composited mode, keep at most one Compact Overlay open per monitor so sibling
        // panes sharing a display never clobber each other's GPU Layer 2 or font atlas.
        if let Some(mon) = self
            .compositor
            .as_ref()
            .filter(|c| c.hwnd() != 0)
            .map(|c| c.pane_monitor(i))
        {
            let others: Vec<usize> = (0..self.overlay.panes.len())
                .filter(|&k| {
                    k != i
                        && self.overlay.panes[k].visible
                        && self
                            .compositor
                            .as_ref()
                            .is_some_and(|c| c.pane_monitor(k) == mon)
                })
                .collect();
            for k in others {
                self.hide(k);
            }
        }
        self.overlay.panes[i].overlay.open(page, invite_mode);
        if self.overlay.panes[i].visible {
            self.overlay.panes[i].render.dirty = true;
            return;
        }
        let Some(r) = self.pane_rect(i) else {
            let pid = self.instances[i].pid;
            self.instances[i].send(&HostMsg::Note { text: format!("overlay: {why} can't open it: no window of the game's (process {pid}) to draw over") });
            return;
        };
        let pad = self.pane_pad(i);
        // The scale the first frame will have (`frame_open`), not the last one's: the
        // pointer starts in the middle of the panel.
        let (w, h) = self.canvas_size(i, &r);
        let ppp = scale_for(h as f32, self.prefs.overlay_scale);
        let p = &mut self.overlay.panes[i];
        p.visible = true;
        p.render.dirty = true;
        p.render.render.invalidate();
        p.nav.cursor = egui::Pos2::new(w as f32 / 2.0 / ppp, h as f32 / 2.0 / ppp);
        p.nav.pointer = false;
        p.nav.click_shown = None;
        // Buttons held while opening don't act on the first frame.
        p.nav.pad_prev = pad;
        p.nav.repeat.reset();
        // Opening ends a hold from the last close (in the hook too). Buttons down now
        // (the game's invite button, pressed to ask for it) are waited for instead: the
        // game's HID controllers are held at a report with them up.
        let held = pad & PAD_BUTTONS != 0;
        p.nav.pads_held = held.then(Instant::now);
        p.nav.game_asked = None;
        p.render.hide_toast_window();
        #[cfg(windows)]
        if let Some(c) = self.compositor.as_mut() {
            c.set_pane_toast(i, None);
        }
        self.update_capture();
        if i == *self.focus {
            if input::allow_global_key_poll() {
                self.overlay.nav.shift = down(VK_SHIFT);
                self.overlay.nav.alt = down(VK_MENU);
                self.overlay.nav.esc_down = down(VK_ESCAPE);
                self.overlay.nav.close_keys_down = [
                    down(VK_TAB as i32),
                    down(VK_F3 as i32),
                    down(VK_F1 as i32),
                    down(VK_F2 as i32),
                ];
            } else {
                self.overlay.nav.shift = false;
                self.overlay.nav.alt = false;
                self.overlay.latch_dismiss_keys();
            }
        }
        self.instances[i].send(&HostMsg::Overlay {
            visible: true,
            why: Some(why.to_string()),
            pads_held: held,
        });
    }

    /// Closes copy `i`'s overlay.
    pub(in super::super) fn hide(&mut self, i: usize) {
        if !self.overlay.panes[i].visible {
            return;
        }
        let pad = self.pane_pad(i);
        let p = &mut self.overlay.panes[i];
        p.visible = false;
        // Buttons still held when it closed don't reach the game as a fresh press
        // (`PAD_BUTTONS`).
        p.nav.pad_prev = pad;
        let held = pad & PAD_BUTTONS != 0;
        p.nav.pads_held = held.then(Instant::now);
        p.render.hide_window();
        p.overlay.tip = None;
        let clear_mon = self.compositor.as_ref().and_then(|c| {
            let mon = c.pane_monitor(i);
            let other_open_on_mon = (0..self.overlay.panes.len())
                .any(|k| k != i && self.overlay.panes[k].visible && c.pane_monitor(k) == mon);
            let shell_owns_mon = self.shell.monitor == Some(mon)
                || (self.layout_studio.active && self.layout_studio.active_monitor == mon);
            if !other_open_on_mon && !shell_owns_mon {
                c.clear_overlay_ui(mon);
                Some(mon)
            } else {
                None
            }
        });
        if let Some(mon) = clear_mon {
            self.set_monitor_overlay_owner(mon, None);
        } else {
            #[cfg(unix)]
            if let Some(mon) = self.compositor.as_ref().map(|c| c.pane_monitor(i))
                && self.shell.monitor != Some(mon)
                && !(self.layout_studio.active && self.layout_studio.active_monitor == mon)
            {
                self.set_monitor_overlay_owner(mon, None);
            }
        }
        // Keys still held when it closed don't reopen it.
        self.overlay.latch_open_keys();
        let _ = input::take_hotkey();
        self.update_capture();
        let inst = &mut self.instances[i];
        inst.unseen.reset();
        inst.send(&HostMsg::Overlay {
            visible: false,
            why: None,
            pads_held: held,
        });
        if let Some(f) = inst.frame.as_mut() {
            f.hide();
        }
    }

    /// Re-enforces per-monitor Compact Overlay invariants after a layout change or monitor
    /// disconnect (hiding any Compact Overlay that landed on the active shell/studio monitor
    /// and deduplicating multiple visible Compact Overlays merged onto the same monitor,
    /// preferring `self.focus` or the lowest pane index), clears stale compositor overlay
    /// layers on monitors that previously owned `OverlayOwner::Pane(i)`, and marks moved
    /// visible panes dirty so they redraw on their new monitor.
    pub(in super::super) fn reconcile_pane_overlay_monitors(&mut self) {
        let to_hide: Vec<usize> = {
            let Some(c) = self.compositor.as_ref() else {
                return;
            };
            let shell_mon = self.shell_active().then_some(self.shell.monitor).flatten();
            let studio_mon = self
                .layout_studio
                .active
                .then_some(self.layout_studio.active_monitor);
            let mut by_mon: std::collections::BTreeMap<usize, Vec<usize>> =
                std::collections::BTreeMap::new();
            let mut hide = Vec::new();
            for (k, p) in self.overlay.panes.iter().enumerate() {
                if !p.visible {
                    continue;
                }
                let mon = c.pane_monitor(k);
                if shell_mon == Some(mon) || studio_mon == Some(mon) {
                    hide.push(k);
                } else {
                    by_mon.entry(mon).or_default().push(k);
                }
            }
            for panes_on_mon in by_mon.into_values() {
                if panes_on_mon.len() > 1 {
                    let keep = if panes_on_mon.contains(&*self.focus) {
                        *self.focus
                    } else {
                        panes_on_mon[0]
                    };
                    for k in panes_on_mon {
                        if k != keep {
                            hide.push(k);
                        }
                    }
                }
            }
            hide
        };
        for idx in to_hide {
            self.hide(idx);
        }

        let stale: Vec<(usize, Vec<usize>, bool)> = {
            let Some(c) = self.compositor.as_ref() else {
                return;
            };
            let mon_count = c.monitors().len();
            let mut out = Vec::new();
            for (mon, slot) in self.shell.monitor_overlay_owner.iter().enumerate() {
                if let Some(OverlayOwner::Pane(pane_idx)) = *slot {
                    let still_here = self.overlay.panes.get(pane_idx).is_some_and(|p| p.visible)
                        && mon < mon_count
                        && c.pane_monitor(pane_idx) == mon;
                    if !still_here {
                        let mut dirty_panes = vec![pane_idx];
                        let mut another_open_here = false;
                        for (k, p) in self.overlay.panes.iter().enumerate() {
                            if p.visible && c.pane_monitor(k) == mon {
                                another_open_here = true;
                                dirty_panes.push(k);
                            }
                        }
                        let should_clear = !another_open_here
                            && !(self.shell.ui.is_visible() && self.shell.monitor == Some(mon))
                            && !(self.layout_studio.active
                                && self.layout_studio.active_monitor == mon);
                        out.push((mon, dirty_panes, should_clear));
                    }
                }
            }
            out
        };
        for (mon, dirty_panes, should_clear) in stale {
            if should_clear && let Some(c) = self.compositor.as_ref() {
                c.clear_overlay_ui(mon);
            }
            self.set_monitor_overlay_owner(mon, None);
            for pane_idx in dirty_panes {
                if let Some(p) = self.overlay.panes.get_mut(pane_idx)
                    && p.visible
                {
                    p.render.dirty = true;
                }
            }
        }
    }
}
