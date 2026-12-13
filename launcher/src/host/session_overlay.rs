use std::time::{Duration, Instant};

use eframe::egui;
use peerparty_protocol::ipc::HostMsg;

use super::*;

/// Per-frame input gathered for an open compact pane overlay.
struct OpenFrameInput {
    nav: Nav,
    events: Vec<egui::Event>,
    moved: bool,
}

/// Target monitor and pane geometry for rendering a compact pane overlay on GPU Layer 2.
struct GpuOverlayTarget {
    mon: usize,
    pane_local: PaneRect,
    mon_size: [u32; 2],
}

impl SessionHost {
    /// Opening hotkeys and buttons while the game is in front, for each overlay that's
    /// closed: the keyboard's hotkeys open the focused copy's, a controller's Home or
    /// chord the overlay of the copy it plays.
    pub(super) fn collect_open_triggers(&mut self) -> Vec<(usize, String, bool, bool)> {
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

    pub(super) fn check_open(&mut self) {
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
    pub(super) fn gamebar_changed(&mut self, open: bool) {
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
    pub(super) fn steam_overlay_changed(&mut self, open: bool) {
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

    /// Where copy `i`'s overlay opens by itself (`Overlay::landing`), with its session's
    /// players known first.
    pub(super) fn landing(&mut self, i: usize) -> Page {
        let seats = self.seats(i);
        self.overlay.panes[i].overlay.seats = seats;
        self.overlay.panes[i].overlay.landing()
    }

    /// Settings changed in the launcher window while the game runs (ui.json, looked at
    /// about once a second): the overlay showing, its size and button pictures, what
    /// opens it, notifications and accepting invites apply at once. Only what changed in
    /// the file is taken, so a `--set` or environment answer for this run stays until
    /// that very setting is changed.
    pub(super) fn reload_prefs(&mut self) {
        if self.prefs.file_checked.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.prefs.file_checked = Instant::now();
        let m = crate::ui::store::Settings::modified();
        if m.is_none() || m == self.prefs.file_seen {
            return;
        }
        let loaded = crate::ui::store::Settings::load();
        if loaded.unread {
            return;
        }
        self.prefs.file_seen = m;
        let now = loaded.prefs.effective_for(&loaded.options(&self.prefs.key));
        let was = std::mem::replace(&mut self.prefs.file_prefs, now.clone());
        let mut p = self.prefs.clone();
        let mut what = Vec::new();
        macro_rules! take {
            ($($f:ident),*) => {$(
                if now.$f != was.$f && p.$f != now.$f {
                    p.$f = now.$f.clone();
                    what.push(stringify!($f));
                }
            )*};
        }
        take!(
            overlay,
            overlay_scale,
            glyphs,
            hotkeys,
            toasts,
            auto_accept,
            perf_hud,
            perf_hud_graph
        );
        if what.is_empty() {
            return;
        }
        self.cur().send(&HostMsg::Note {
            text: format!(
                "overlay: settings changed in the PeerParty window, applied now: {}",
                what.join(", ")
            ),
        });
        let accept = p.auto_accept != self.prefs.auto_accept;
        self.prefs.set(p);
        if accept {
            for k in 0..self.instances.len() {
                self.send_settings(k);
            }
        }
        // The footers name the hotkeys; the size and pictures show at once.
        self.shell.ui.sync_prefs(&self.prefs);
        self.refresh_hints();
        self.redraw_all();
    }

    /// Opens copy `i`'s overlay on `page`. `why` goes into the game's log: what opened it.
    pub(super) fn show(&mut self, i: usize, page: Page, invite_mode: bool, why: &str) {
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
    pub(super) fn hide(&mut self, i: usize) {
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
    pub(super) fn reconcile_pane_overlay_monitors(&mut self) {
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

    pub(super) fn save_prefs(&mut self) {
        self.prefs.save();
        self.shell.ui.sync_prefs(&self.prefs);
    }

    /// The overlay's settings the hook in copy `i` acts on.
    pub(super) fn send_settings(&self, i: usize) {
        let inst = &self.instances[i];
        inst.send(&HostMsg::Set {
            key: "auto_accept".into(),
            value: if self.prefs.auto_accept {
                "auto"
            } else {
                "ask"
            }
            .into(),
        });
    }

    /// Navigation for copy `i`'s open overlay: from the keyboard (through the hooks) and
    /// mouse while it's the focused copy's, and from its player's controller, with
    /// repeat for held directions. Also closes on a hotkey.
    pub(super) fn gather(&mut self, i: usize, r: Rect) -> (Nav, Vec<egui::Event>, bool) {
        let mut nav = Nav::default();
        let mut events = Vec::new();
        let mut moved = false;
        let screen = self.overlay.panes[i].render.screen_points();
        let ppp = self.overlay.panes[i].render.ppp;
        let canvas = (
            self.overlay.panes[i].render.render.canvas.w,
            self.overlay.panes[i].render.render.canvas.h,
        );
        let hotkeys = self.hotkeys();
        // The PC's keyboard and mouse belong to the focused copy only when Unified Shell
        // / Layout Studio is not active (otherwise `ShellUi` owns the shared input queue
        // even if `self.focus` is on another monitor).
        let kbm_owner = i == *self.focus && !self.shell_active();
        let global_poll = input::allow_global_key_poll();
        let taken = if kbm_owner { input::take() } else { Vec::new() };
        let shift = &mut self.overlay.nav.shift;
        let alt = &mut self.overlay.nav.alt;
        let n = &mut self.overlay.panes[i].nav;
        let mut hook_esc = false;
        let mut hook_close = [false; 4];
        for ev in taken {
            match ev {
                input::Input::Key { vk, down: is_down } => {
                    if vk == 0x10 || vk == 0xA0 || vk == 0xA1 {
                        *shift = is_down;
                        continue;
                    }
                    if vk == 0x12 || vk == 0xA4 || vk == 0xA5 {
                        *alt = is_down;
                        continue;
                    }
                    if !is_down {
                        continue;
                    }
                    let shift_now = *shift || (global_poll && down(VK_SHIFT));
                    let alt_now = *alt || (global_poll && down(VK_MENU));
                    if shift_now
                        && !alt_now
                        && let Some(k) = hotkeys.iter().position(|(on, k)| *on && *k == vk)
                    {
                        nav.close = true;
                        hook_close[k] = true;
                        continue;
                    }
                    match vk {
                        0x26 => nav.up = true,
                        0x28 => nav.down = true,
                        0x25 => nav.left = true,
                        0x27 => nav.right = true,
                        0x0D | 0x20 => nav.select = true,
                        0x2E | 0x58 => nav.second = true,
                        0x59 => nav.third = true,
                        0x1B => {
                            nav.back = true;
                            hook_esc = true;
                        }
                        0x08 => nav.back = true,
                        0x51 | 0x21 => nav.prev_tab = true,
                        0x45 | 0x22 => nav.next_tab = true,
                        0x09 if shift_now => nav.prev_tab = true,
                        0x09 => nav.next_tab = true,
                        _ => {}
                    }
                }
                input::Input::Move { dx, dy } => {
                    n.cursor.x = (n.cursor.x + dx as f32 / ppp).clamp(0.0, screen.x - 1.0);
                    n.cursor.y = (n.cursor.y + dy as f32 / ppp).clamp(0.0, screen.y - 1.0);
                    moved = true;
                    // A click after a move acts: the pointer shows from the move on.
                    n.pointer = true;
                }
                input::Input::Button { left, down } => {
                    // A click while the pointer is hidden only shows it: the player
                    // hasn't seen where it is, so it doesn't act there.
                    if !n.pointer && down {
                        n.pointer = true;
                        n.click_shown = Some(left);
                        events.push(egui::Event::PointerMoved(n.cursor));
                        continue;
                    }
                    if !down && n.click_shown == Some(left) {
                        n.click_shown = None;
                        continue;
                    }
                    if !n.pointer {
                        n.pointer = true;
                        events.push(egui::Event::PointerMoved(n.cursor));
                    }
                    events.push(egui::Event::PointerButton {
                        pos: n.cursor,
                        button: if left {
                            egui::PointerButton::Primary
                        } else {
                            egui::PointerButton::Secondary
                        },
                        pressed: down,
                        modifiers: egui::Modifiers::NONE,
                    });
                }
                input::Input::Wheel(d) => events.push(egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Line,
                    delta: egui::vec2(0.0, d),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Unknown,
                    modifiers: egui::Modifiers::NONE,
                }),
                input::Input::Pos { x, y } => {
                    let next = map_desktop_pos_to_pane(x, y, r, canvas, ppp, screen);
                    if (next - n.cursor).length_sq() > 0.01 || !n.pointer {
                        n.cursor = next;
                        moved = true;
                        n.pointer = true;
                    }
                }
            }
        }
        if moved {
            n.pointer = true;
            events.insert(0, egui::Event::PointerMoved(n.cursor));
        }
        if kbm_owner && global_poll {
            let keys_now = [
                down(VK_TAB as i32),
                down(VK_F3 as i32),
                down(VK_F1 as i32),
                down(VK_F2 as i32),
            ];
            let (poll_back, poll_close) = poll_dismiss_keys(
                hotkeys,
                down(VK_SHIFT),
                down(VK_MENU),
                down(VK_ESCAPE),
                keys_now,
                &mut self.overlay.nav.esc_down,
                &mut self.overlay.nav.close_keys_down,
            );
            nav.back |= poll_back;
            nav.close |= poll_close;
            if hook_esc {
                self.overlay.nav.esc_down = true;
            }
            for k in 0..4 {
                if hook_close[k] {
                    self.overlay.nav.close_keys_down[k] = true;
                }
            }
        } else if kbm_owner {
            // Keep global-poll latches high while monitor-scoped input is active so a later
            // transition back to global polling cannot trigger a false rising edge.
            self.overlay.latch_dismiss_keys();
        }
        let pad = self.pane_pad(i);
        if let Some(&style) = self.pane_styles().get(i) {
            self.overlay.panes[i].overlay.style = style;
        }
        let n = &mut self.overlay.panes[i].nav;
        let pressed = pad & !n.pad_prev;
        n.pad_prev = pad;
        // Held directions repeat after 400 ms, every 110 ms.
        let dirs = pad & (pad::UP | pad::DOWN | pad::LEFT | pad::RIGHT);
        let fire = pressed | n.repeat.step(dirs, Instant::now());
        nav.up |= fire & pad::UP != 0;
        nav.down |= fire & pad::DOWN != 0;
        nav.left |= fire & pad::LEFT != 0;
        nav.right |= fire & pad::RIGHT != 0;
        nav.select |= pressed & pad::SOUTH != 0;
        nav.second |= pressed & pad::WEST != 0;
        nav.third |= pressed & pad::NORTH != 0;
        nav.back |= pressed & pad::EAST != 0;
        nav.prev_tab |= pressed & pad::LB != 0;
        nav.next_tab |= pressed & pad::RB != 0;
        // Home only opens the overlay (B goes back and closes, Start closes).
        nav.close |= pressed & pad::START != 0;
        // Controller or keyboard navigation hides the pointer (and its hover) until the
        // mouse moves again.
        if n.pointer && !moved && nav.any() {
            n.pointer = false;
            events.push(egui::Event::PointerGone);
        }
        (nav, events, moved)
    }

    /// Copy `i`'s open overlay: its input, and a frame when something changed.
    pub(super) fn frame_open(&mut self, i: usize) {
        self.overlay.panes[i].render.fonts();
        let Some(r) = self.pane_rect(i) else { return };
        let pending = i == *self.focus && !self.shell_active() && input::pending();
        if pending && self.overlay.panes[i].render.last_frame.elapsed() < FRAME_GAP {
            // Soon: the loop wakes again when the gap is over.
            return;
        }
        let size = self.canvas_size(i, &r);
        let scale = scale_for(size.1 as f32, self.prefs.overlay_scale);
        self.sync_open_pane_state(i, r, size, scale);
        let (nav, events, moved) = self.gather(i, r);
        let frame = OpenFrameInput { nav, events, moved };
        let mut cmds = Vec::new();
        let mut prefs = self.prefs.clone();
        if let Some(target) = self.gpu_overlay_target(i) {
            self.render_open_pane_gpu(i, target, frame, &mut prefs, &mut cmds);
        } else if !self.render_open_pane_software(i, r, frame, &mut prefs, &mut cmds) {
            return;
        }
        if self.prefs.set(prefs) {
            self.save_prefs();
            for k in 0..self.instances.len() {
                self.send_settings(k);
            }
            // The footers name the hotkeys.
            self.refresh_hints();
            self.redraw_all();
        }
        self.apply_open_pane_commands(i, cmds);
    }

    /// Synchronizes canvas dimensions, expired notices, controller seats, audio mute/output,
    /// live FPS telemetry, and monitor badge state into pane `i`'s overlay before drawing.
    fn sync_open_pane_state(&mut self, i: usize, r: Rect, (w, h): (usize, usize), scale: f32) {
        {
            let canvas = &self.overlay.panes[i].render.render.canvas;
            let pane = (
                usize::try_from(r.right - r.left).unwrap_or(0),
                usize::try_from(r.bottom - r.top).unwrap_or(0),
            );
            if (canvas.w, canvas.h) != (w, h) && (w, h) != pane {
                self.instances[i].send(&HostMsg::Note {
                    text: format!(
                        "overlay: drawn inside the game's {w}x{h} frames (its pane on screen is {}x{})",
                        pane.0, pane.1
                    ),
                });
            }
            self.overlay.panes[i].render.fit(w, h, scale);
            self.overlay.expire_notice(i, Instant::now());
        }
        let seats = self.seats(i);
        if self.overlay.panes[i].overlay.seats != seats {
            self.overlay.panes[i].overlay.seats = seats;
            self.overlay.panes[i].render.dirty = true;
        }
        let audio_muted = self.audio.is_slot_muted(i, self.instances[i].pid);
        #[cfg(unix)]
        let audio_output = (self.audio.per_display_enabled()
            || self
                .compositor
                .as_ref()
                .is_some_and(|c| c.monitors().len() > 1))
        .then(|| self.audio.slot_output_label(i));
        #[cfg(not(unix))]
        let audio_output: Option<String> = None;
        let (fps, frame_ms) = self.sample_open_pane_perf(i);
        let (can_open_full_menu, monitor_label) =
            match self.compositor.as_ref().filter(|c| c.hwnd() != 0) {
                Some(c) => {
                    let mon = c.pane_monitor(i);
                    let label = if c.monitors().len() > 1 {
                        Some(format!("Monitor {}", mon + 1))
                    } else {
                        None
                    };
                    (true, label)
                }
                None => (false, None),
            };
        let ov = &mut self.overlay.panes[i].overlay;
        if ov.audio_muted != audio_muted
            || ov.audio_output != audio_output
            || ov.fps != fps
            || ov.frame_ms != frame_ms
            || ov.can_open_full_menu != can_open_full_menu
            || ov.monitor_label != monitor_label
        {
            ov.audio_muted = audio_muted;
            ov.audio_output = audio_output;
            ov.fps = fps;
            ov.frame_ms = frame_ms;
            ov.can_open_full_menu = can_open_full_menu;
            ov.monitor_label = monitor_label;
            self.overlay.panes[i].render.dirty = true;
        }
    }

    /// Samples or reuses the latest per-copy FPS / frame time telemetry for pane `i`.
    fn sample_open_pane_perf(&mut self, i: usize) -> (Option<f32>, Option<f32>) {
        let snap = if self.perf.monitor.needs_sample(
            self.instances.len(),
            perf::SampleMode::Full,
            Instant::now(),
        ) {
            let pane_mon = self.compositor.as_ref().map_or(0, |c| c.pane_monitor(i));
            let target_hz = self.cached_monitor_refresh_hz(pane_mon);
            let diag = self.diag_context();
            perf::sample_instances(
                &mut self.perf.monitor,
                &self.instances,
                self.compositor.as_ref(),
                target_hz,
                &self.perf.monitor_refresh_hz,
                diag,
                perf::SampleMode::Full,
            )
        } else {
            self.perf.monitor.snapshot()
        };
        snap.copies
            .get(i)
            .filter(|c| !c.gone && c.fps > 0.0)
            .map_or((None, None), |c| (Some(c.fps), Some(c.frame_ms)))
    }

    /// Returns GPU Layer 2 overlay target geometry when pane `i`'s monitor supports GPU
    /// overlays and is not currently owned by `ShellUi`.
    fn gpu_overlay_target(&self, i: usize) -> Option<GpuOverlayTarget> {
        let c = self.compositor.as_ref().filter(|c| c.hwnd() != 0)?;
        let mon = c.pane_monitor(i);
        if c.supports_gpu_overlay(mon) && self.shell.monitor != Some(mon) {
            let pane_local = c.display_panes().get(i).copied()?;
            let mon_b = c.monitors().get(mon).copied().unwrap_or_else(|| c.bounds());
            Some(GpuOverlayTarget {
                mon,
                pane_local,
                mon_size: [mon_b.width, mon_b.height],
            })
        } else {
            None
        }
    }

    /// Draws pane `i`'s compact overlay onto the compositor's GPU Layer 2 pipeline and
    /// synchronizes the monitor's GPU texture cache on owner transitions.
    fn render_open_pane_gpu(
        &mut self,
        i: usize,
        target: GpuOverlayTarget,
        frame: OpenFrameInput,
        prefs: &mut Prefs,
        cmds: &mut Vec<Cmd>,
    ) {
        let started = self.started;
        let gpu_frame = {
            let p = &mut self.overlay.panes[i];
            if frame.nav.any() || !frame.events.is_empty() || frame.moved {
                p.render.dirty = true;
            }
            if !p.render.dirty {
                None
            } else {
                let PaneOverlay {
                    overlay,
                    render: draw,
                    nav: pnav,
                    ..
                } = p;
                let ppp = draw.ppp.clamp(0.5, 4.0);
                let off = egui::vec2(
                    target.pane_local.x as f32 / ppp,
                    target.pane_local.y as f32 / ppp,
                );
                let mon_events: Vec<egui::Event> = frame
                    .events
                    .into_iter()
                    .map(|ev| match ev {
                        egui::Event::PointerMoved(pos) => egui::Event::PointerMoved(pos + off),
                        egui::Event::PointerButton {
                            pos,
                            button,
                            pressed,
                            modifiers,
                        } => egui::Event::PointerButton {
                            pos: pos + off,
                            button,
                            pressed,
                            modifiers,
                        },
                        other => other,
                    })
                    .collect();
                let cursor = pnav.pointer.then_some(pnav.cursor + off);
                let pane_rect = [
                    target.pane_local.x as f32,
                    target.pane_local.y as f32,
                    target.pane_local.width as f32,
                    target.pane_local.height as f32,
                ];
                draw.draw_gpu(
                    overlay,
                    pane_rect,
                    target.mon_size,
                    ppp,
                    started.elapsed().as_secs_f64(),
                    frame.nav,
                    mon_events,
                    cursor,
                    prefs,
                    cmds,
                )
            }
        };
        if let Some((layer, delta)) = gpu_frame {
            let owner = OverlayOwner::Pane(i);
            let need_snapshot = self
                .shell
                .monitor_overlay_owner
                .get(target.mon)
                .copied()
                .flatten()
                != Some(owner);
            let mut out_delta = if need_snapshot {
                self.overlay.panes[i].render.gpu_tex_cache.snapshot_delta()
            } else {
                eframe::egui::TexturesDelta::default()
            };
            self.overlay.panes[i]
                .render
                .gpu_tex_cache
                .apply_delta(delta.clone());
            out_delta.append(delta);
            if let Some(c) = self.compositor.as_ref() {
                c.set_overlay_ui(target.mon, Some(layer), out_delta);
                self.set_monitor_overlay_owner(target.mon, Some(owner));
            } else {
                out_delta.clear();
            }
        }
    }

    /// Rasterizes pane `i`'s compact overlay on the CPU canvas and presents it to the
    /// layered window, in-game hook ring, or Unix compositor overlay surface.
    /// Returns `false` when the frame was skipped (nothing dirty and pointer unchanged).
    fn render_open_pane_software(
        &mut self,
        i: usize,
        r: Rect,
        frame: OpenFrameInput,
        prefs: &mut Prefs,
        cmds: &mut Vec<Cmd>,
    ) -> bool {
        let started = self.started;
        #[cfg(unix)]
        let needs_unix_recomposite = self.uses_unix_compositor_overlay(i)
            && self.compositor.as_ref().is_some_and(|c| {
                let mon = c.pane_monitor(i);
                matches!(
                    self.shell.monitor_overlay_owner.get(mon).copied().flatten(),
                    None | Some(OverlayOwner::Shell)
                )
            });
        let p = &mut self.overlay.panes[i];
        if frame.nav.any() || !frame.events.is_empty() {
            p.render.dirty = true;
        }
        let want_pointer = p.nav.pointer && !matches!(p.render.cursor_icon, egui::CursorIcon::None);
        let pointer_changed = frame.moved || want_pointer != p.render.render.pointer_shown();
        #[cfg(unix)]
        let skip_frame = !p.render.dirty && !pointer_changed && !needs_unix_recomposite;
        #[cfg(not(unix))]
        let skip_frame = !p.render.dirty && !pointer_changed;
        if skip_frame {
            return false;
        }
        p.render.last_frame = Instant::now();
        let mut rects: Vec<[i32; 4]> = Vec::new();
        // The pointer comes off first: what's under it is the frame without it.
        p.render.render.pointer_off(&mut rects);
        let PaneOverlay {
            overlay,
            render: draw,
            nav: pnav,
            ..
        } = p;
        if draw.dirty {
            draw.dirty = false;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    draw.screen_points(),
                )),
                time: Some(started.elapsed().as_secs_f64()),
                events: frame.events,
                ..Default::default()
            };
            draw.ctx.set_pixels_per_point(draw.ppp);
            overlay.paints_background = false;
            let out = draw
                .ctx
                .run_ui(input, |ui| overlay.frame(ui, frame.nav, prefs, cmds));
            draw.cursor_icon = out.platform_output.cursor_icon;
            if out
                .viewport_output
                .values()
                .any(|v| v.repaint_delay < Duration::from_millis(100))
            {
                draw.dirty = true;
            }
            draw.render.draw(
                &draw.ctx,
                out,
                |screen| ui::background(ui::panel_rect(screen)),
                &mut rects,
            );
        }
        if pnav.pointer {
            draw.render.pointer_on(
                &draw.ctx,
                pnav.cursor,
                draw.ppp,
                draw.cursor_icon,
                &mut rects,
            );
        }
        #[cfg(unix)]
        let should_present = !rects.is_empty() || needs_unix_recomposite;
        #[cfg(not(unix))]
        let should_present = !rects.is_empty();
        if should_present {
            #[cfg(unix)]
            if let Some(mon) = self.present_unix_composited_panes(i) {
                self.set_monitor_overlay_owner(mon, Some(OverlayOwner::Pane(i)));
                self.instances[i].unseen.reset();
                if let Some(f) = self.instances[i].frame.as_mut() {
                    f.hide();
                }
                return true;
            }
            let ingame = self.use_ingame_for(i);
            let p = &mut self.overlay.panes[i];
            p.render.present(
                &mut self.instances[i],
                &p.overlay,
                ingame,
                r.left,
                r.top,
                &rects,
            );
        }
        true
    }

    /// Blits all open pane canvases on pane `i`'s monitor into a monitor-sized RGBA buffer
    /// for the Unix Vulkan compositor fallback path, returning the target monitor index.
    #[cfg(unix)]
    fn present_unix_composited_panes(&self, i: usize) -> Option<usize> {
        if !self.uses_unix_compositor_overlay(i) {
            return None;
        }
        let c = self.compositor.as_ref()?;
        let mon = c.pane_monitor(i);
        let mon_b = c.monitors().get(mon).copied().unwrap_or_else(|| c.bounds());
        let (mw, mh) = (mon_b.width as usize, mon_b.height as usize);
        if mw == 0 || mh == 0 {
            return None;
        }
        let mut rgba = vec![0u8; mw * mh * 4];
        let display_panes = c.display_panes();
        for (k, pane_ov) in self.overlay.panes.iter().enumerate() {
            if pane_ov.visible
                && c.pane_monitor(k) == mon
                && let Some(pr) = display_panes.get(k)
            {
                blit_canvas_into_monitor_rgba(
                    &mut rgba,
                    mw,
                    mh,
                    &pane_ov.render.render.canvas,
                    pr.x,
                    pr.y,
                );
            }
        }
        let ov = std::sync::Arc::new(super::vkblit::OverlayPixels {
            width: mon_b.width,
            height: mon_b.height,
            rgba,
        });
        c.set_overlay_pixels(mon, Some(ov));
        Some(mon)
    }

    /// Dispatches UI commands emitted by pane `i`'s compact overlay during `frame_open`.
    fn apply_open_pane_commands(&mut self, i: usize, cmds: Vec<Cmd>) {
        for c in cmds {
            match c {
                // Internet play is the session's, not one player's: every copy switches.
                Cmd::Hook(m @ HostMsg::Set { .. }) if matches!(&m, HostMsg::Set { key, .. } if key == "internet") => {
                    for inst in self.instances.iter().filter(|c| !c.is_gone()) {
                        inst.send(&m);
                    }
                }
                Cmd::Hook(m) => self.instances[i].send(&m),
                Cmd::Close => self.hide(i),
                Cmd::Prefs => {}
                Cmd::FixFirewall(_) if self.firewall.watcher.fixing() => {}
                Cmd::FixFirewall(public) => {
                    if desktop::exclusive_fullscreen() {
                        // Windows' permission prompt would hide behind the game.
                        let p = &mut self.overlay.panes[i];
                        p.overlay.notice = Some((
                            crate::t!("toast.fullscreen_fix").into(),
                            Instant::now() + Duration::from_secs(10),
                        ));
                        p.render.dirty = true;
                    } else {
                        self.hide(i);
                        self.firewall.watcher.fix(public);
                    }
                }
                Cmd::SwapSeat(k) => self.swap_seat(k, i),
                Cmd::FreeSeat(k) => self.free_seat(k, i),
                Cmd::AddPadSlot(k) => {
                    if let Some(mut prof) = self.routing.profiles.get(k).cloned()
                        && prof.pads.len() < peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE
                    {
                        prof.pads.push(PadPortBinding::AnyPad);
                        self.apply_live_profile(k, prof);
                    }
                }
                Cmd::KeyboardStep(d) => self.keyboard_step(d),
                Cmd::OpenLayoutStudio => {
                    if !self.open_shell_from_compact_overlay(i, shell_ui::ShellTab::Layout) {
                        self.open_layout_studio();
                    }
                }
                Cmd::ToggleGameAudioMute => {
                    if let Some(inst) = self.instances.get(i) {
                        let muted = self.audio.get_mut().toggle_slot(i, inst.pid);
                        self.overlay.panes[i].overlay.audio_muted = muted;
                        self.overlay.panes[i].render.dirty = true;
                        let msg = if muted {
                            format!("session: muted player {}'s game audio", i + 1)
                        } else {
                            format!("session: unmuted player {}'s game audio", i + 1)
                        };
                        inst.send(&HostMsg::Note { text: msg });
                    }
                }
                Cmd::OpenFullMenu => {
                    self.open_shell_from_compact_overlay(i, shell_ui::ShellTab::Players);
                }
            }
        }
    }

    /// Transitions from pane `i`'s compact overlay into `ShellUi` on the pane's monitor,
    /// or shows a notice when `ShellUi` is already open on a different monitor.
    /// Returns `false` if no compositor window is active.
    fn open_shell_from_compact_overlay(&mut self, i: usize, tab: shell_ui::ShellTab) -> bool {
        let Some(target_mon) = self
            .compositor
            .as_ref()
            .filter(|c| c.hwnd() != 0)
            .map(|c| c.pane_monitor(i))
        else {
            return false;
        };
        if self.shell_active() && self.shell.monitor.is_some_and(|m| m != target_mon) {
            let other = self.shell.monitor.unwrap_or(0);
            let msg = format!("Full Menu is open on Monitor {}", other + 1);
            self.overlay.panes[i].overlay.notice =
                Some((msg.clone(), Instant::now() + Duration::from_secs(4)));
            self.overlay.panes[i].overlay.toast(msg, String::new());
            self.overlay.panes[i].render.dirty = true;
        } else {
            self.hide(i);
            self.open_shell_on(target_mon, Some(i), tab, "compact-overlay", false, false);
        }
        true
    }

    /// Checks Windows Firewall for the game now and then (only while PeerParty's engine
    /// runs in it), and picks up a fix's result.
    pub(super) fn firewall_tick(&mut self) {
        let f = *self.focus;
        match self.firewall.watcher.tick(
            self.overlay.panes[f]
                .overlay
                .state
                .lan_unreachable
                .is_some(),
        ) {
            Some(FirewallEvent::Fixed { message, ok }) => {
                if self.shell.ui.is_visible() {
                    let col = if ok {
                        crate::ui::theme::GOOD
                    } else {
                        crate::ui::theme::WARN
                    };
                    self.shell.ui.show_toast(message.clone(), col);
                }
                let p = &mut self.overlay.panes[f];
                if p.visible {
                    p.overlay.notice = Some((message, Instant::now() + Duration::from_secs(10)));
                } else {
                    p.overlay.toast(
                        if ok {
                            crate::t!("toast.firewall_fixed")
                        } else {
                            crate::t!("toast.firewall")
                        },
                        message,
                    );
                }
                p.render.dirty = true;
            }
            Some(FirewallEvent::Checked {
                verdict,
                newly_blocked,
            }) => {
                let fw = firewall_row(&verdict);
                if newly_blocked && !self.overlay.panes[f].visible {
                    let hint = self.open_hint();
                    let title = fw.as_ref().map(|f| f.title.clone()).unwrap_or_default();
                    self.overlay.panes[f]
                        .overlay
                        .toast(title, crate::t!("toast.firewall_blocks", keys = hint));
                }
                self.firewall.status.set(fw.clone());
                for p in &mut self.overlay.panes {
                    if p.overlay.firewall != fw {
                        p.overlay.firewall = fw.clone();
                        p.render.dirty = true;
                    }
                }
            }
            None => {}
        }
    }

    /// Whether to draw inside copy `i`'s frames (`draws_inside`).
    pub(super) fn use_ingame_for(&self, i: usize) -> bool {
        let c = &self.instances[i];
        draws_inside(
            desktop::DRAWS_OVER_GAMES,
            c.prefer_ingame,
            &self.prefs.draw,
            c.ingame,
            desktop::exclusive_fullscreen,
        )
    }

    /// Whether copy `i`'s Compact Overlay composites directly onto its Linux/SteamOS
    /// Vulkan compositor window rather than depending on in-game frame injection.
    #[cfg(unix)]
    pub(super) fn uses_unix_compositor_overlay(&self, i: usize) -> bool {
        self.compositor
            .as_ref()
            .filter(|c| c.hwnd() != 0)
            .is_some_and(|c| self.shell.monitor != Some(c.pane_monitor(i)))
    }

    /// Whether to draw inside the focused copy's frames (`draws_inside`).
    #[cfg_attr(not(all(windows, test)), allow(dead_code))]
    pub(super) fn use_ingame(&self) -> bool {
        self.use_ingame_for(*self.focus)
    }

    /// Each copy's corner notifications, inside its own pane, while its overlay is closed.
    pub(super) fn frame_toasts(&mut self) {
        let front = self.in_front();
        let shell_open = self.shell_active();
        let time = self.started.elapsed().as_secs_f64();
        let scale = self.prefs.overlay_scale;
        #[cfg(unix)]
        self.frame_unix_compositor_toasts(scale, time);
        for i in 0..self.overlay.panes.len() {
            if self.overlay.panes[i].visible {
                #[cfg(windows)]
                if let Some(c) = self.compositor.as_mut() {
                    c.set_pane_toast(i, None);
                }
                continue;
            }
            if self.instances[i].is_gone() || !self.overlay.panes[i].overlay.has_toasts() {
                self.overlay.panes[i].render.hide_toast_window();
                #[cfg(windows)]
                if let Some(c) = self.compositor.as_mut() {
                    c.set_pane_toast(i, None);
                }
                self.overlay.panes[i].toasts_held = None;
                if let Some(f) = self.instances[i].frame.as_mut() {
                    f.hide();
                }
                continue;
            }
            // In composited split screen, draw toasts inside each pane in Layer 1 so they
            // scale with the pane and stay under the Shell UI / Layout Studio.
            #[cfg(windows)]
            if self.compositor.as_ref().is_some_and(|c| c.has_gpu_toast(i)) {
                self.overlay.panes[i].toasts_held = None;
                let Some(r) = self.pane_rect(i) else {
                    self.overlay.panes[i].render.hide_toast_window();
                    if let Some(c) = self.compositor.as_mut() {
                        c.set_pane_toast(i, None);
                    }
                    continue;
                };
                let update = {
                    let p = &mut self.overlay.panes[i];
                    p.render.toasts_compositor(&mut p.overlay, r, scale, time)
                };
                if let Some(update) = update
                    && let Some(c) = self.compositor.as_mut()
                {
                    c.set_pane_toast(i, update);
                }
                continue;
            }
            #[cfg(unix)]
            if self
                .compositor
                .as_ref()
                .is_some_and(|c| c.has_unix_toast_output(c.pane_monitor(i)))
            {
                self.overlay.panes[i].toasts_held = None;
                if let Some(f) = self.instances[i].frame.as_mut() {
                    f.hide();
                }
                continue;
            }
            // A toast in a window of its own is topmost: while another program or the
            // split-screen shell UI is in front it would sit over it, so it waits (one
            // drawn inside the game goes wherever the game goes), and the time away
            // doesn't count against it (the last three are kept).
            let ingame = self.use_ingame_for(i);
            if !(ingame && self.instances[i].frame.is_some()) && (!front || shell_open) {
                let p = &mut self.overlay.panes[i];
                p.render.hide_toast_window();
                let now = Instant::now();
                if let Some(last) = p.toasts_held.replace(now) {
                    p.overlay.delay_toasts(now - last);
                }
                continue;
            }
            self.overlay.panes[i].toasts_held = None;
            let Some(r) = self.pane_rect(i) else {
                self.overlay.panes[i].render.hide_toast_window();
                continue;
            };
            let frames = self.instances[i]
                .viewport
                .as_ref()
                .filter(|v| ingame && v.width > 100 && v.height > 100)
                .map(|v| (v.width, v.height));
            let p = &mut self.overlay.panes[i];
            p.render.fonts();
            p.render.toasts(
                &mut self.instances[i],
                &mut p.overlay,
                ingame,
                r,
                frames,
                scale,
                time,
            );
        }
    }

    /// Updates optional RTSS-style top-left per-pane Performance HUDs during live play
    /// at 2 Hz (Windows Layer 1 GPU quad; Linux handled inside `frame_unix_compositor_toasts`).
    /// Does zero sampling or allocation when `PerfHudMode::Off`.
    pub(super) fn frame_perf_hud(&mut self) {
        #[cfg(windows)]
        {
            let mode = perf::PerfHudMode::from_pref(&self.prefs.perf_hud);
            if mode == perf::PerfHudMode::Off {
                if self.perf.hud_pushed {
                    self.perf.hud_pushed = false;
                    self.perf.hud_gen = None;
                    if let Some(c) = self.compositor.as_mut() {
                        for i in 0..self.instances.len() {
                            c.set_pane_hud(i, None);
                        }
                    }
                }
                return;
            }
            if self.compositor.as_ref().is_none_or(|c| c.hwnd() == 0) {
                return;
            }
            if self.perf.monitor.needs_sample(
                self.instances.len(),
                perf::SampleMode::Full,
                Instant::now(),
            ) {
                let target_hz = self.cached_monitor_refresh_hz(0);
                let diag = self.diag_context();
                perf::sample_instances(
                    &mut self.perf.monitor,
                    &self.instances,
                    self.compositor.as_ref(),
                    target_hz,
                    &self.perf.monitor_refresh_hz,
                    diag,
                    perf::SampleMode::Full,
                );
            }
            let (snap_gen, snap) = self.perf.monitor.snapshot_with_gen();
            if snap_gen == 0 || self.perf.hud_gen == Some(snap_gen) {
                return;
            }
            self.perf.hud_gen = Some(snap_gen);
            let scale = self.prefs.overlay_scale;
            let time = self.started.elapsed().as_secs_f64();
            let show_graph = self.prefs.perf_hud_graph;
            let sync = self.studio_sync();
            let global_cap = match *self.perf.fps_cap {
                crate::launch::FpsCap::Fixed(n) => n,
                _ => 0,
            };
            let Some((display_panes, upscale)) = self
                .compositor
                .as_ref()
                .map(|c| (c.display_panes(), c.upscale()))
            else {
                return;
            };
            let mut updates: Vec<(usize, Option<std::sync::Arc<super::gpu::PaneToast>>)> =
                Vec::with_capacity(self.instances.len());
            for (i, inst) in self.instances.iter().enumerate() {
                if inst.is_gone() || self.overlay.panes.get(i).is_some_and(|p| p.visible) {
                    updates.push((i, None));
                    continue;
                }
                let Some(pr) = display_panes
                    .get(i)
                    .copied()
                    .filter(|p| p.width >= 120 && p.height >= 60)
                else {
                    updates.push((i, None));
                    continue;
                };
                let Some(copy) = snap.copies.get(i) else {
                    updates.push((i, None));
                    continue;
                };
                let cap = self
                    .perf
                    .pane_fps_caps
                    .get(i)
                    .copied()
                    .flatten()
                    .unwrap_or(global_cap);
                let tfps = if cap > 0 {
                    f32::from(cap)
                } else {
                    let hz = copy.monitor_hz.max(30) as f32;
                    match sync {
                        StudioSync::Half => hz * 0.5,
                        StudioSync::Third => hz / 3.0,
                        _ => hz,
                    }
                };
                let hud = self.perf.hud_renderer.render_win_hud(
                    pr.width, pr.height, scale, time, copy, tfps, mode, show_graph, upscale,
                );
                updates.push((i, hud));
            }
            if let Some(c) = self.compositor.as_mut() {
                for (i, hud) in updates {
                    c.set_pane_hud(i, hud);
                }
            }
            self.perf.hud_pushed = true;
        }
    }

    /// Composites lightweight corner toasts (and optional 2 Hz RTSS performance HUDs)
    /// directly onto each active Linux/SteamOS Vulkan compositor monitor whenever no full
    /// `ShellUi`, `LayoutStudio`, or Compact Overlay owns that monitor.
    #[cfg(unix)]
    fn frame_unix_compositor_toasts(&mut self, scale: f32, time: f64) {
        let hud_mode = perf::PerfHudMode::from_pref(&self.prefs.perf_hud);
        let hud_active = hud_mode != perf::PerfHudMode::Off;
        let (hud_tick, perf_snap) = if hud_active {
            if self.perf.monitor.needs_sample(
                self.instances.len(),
                perf::SampleMode::Full,
                Instant::now(),
            ) {
                let target_hz = self.cached_monitor_refresh_hz(0);
                let diag = self.diag_context();
                perf::sample_instances(
                    &mut self.perf.monitor,
                    &self.instances,
                    self.compositor.as_ref(),
                    target_hz,
                    &self.perf.monitor_refresh_hz,
                    diag,
                    perf::SampleMode::Full,
                );
            }
            let (snap_gen, snap) = self.perf.monitor.snapshot_with_gen();
            // Key directly on the published background snapshot generation so the HUD
            // redraws immediately when each ~2 Hz sample arrives and stays cached in between.
            (Some(snap_gen), Some(snap))
        } else {
            (None, None)
        };
        let Some((monitors, display_panes, pane_monitors, upscale)) =
            self.compositor.as_ref().map(|c| {
                let mons = c.monitors().to_vec();
                let panes = c.display_panes();
                let p_mons: Vec<usize> = (0..self.overlay.panes.len())
                    .map(|i| c.pane_monitor(i))
                    .collect();
                (mons, panes, p_mons, c.upscale())
            })
        else {
            return;
        };
        let mon_count = monitors.len();
        let studio_mon = self.layout_studio.active.then(|| {
            self.layout_studio
                .active_monitor
                .min(mon_count.saturating_sub(1))
        });
        let sync = self.studio_sync();
        let global_cap = match *self.perf.fps_cap {
            crate::launch::FpsCap::Fixed(n) => n,
            _ => 0,
        };
        let show_graph = self.prefs.perf_hud_graph;
        for (mon, mon_b) in monitors.iter().enumerate() {
            let Some(use_gpu_egui) = self
                .compositor
                .as_ref()
                .filter(|c| c.has_unix_toast_output(mon))
                .map(|c| c.supports_gpu_overlay(mon))
            else {
                continue;
            };
            let owner = self.shell.monitor_overlay_owner.get(mon).copied().flatten();
            let (mw, mh) = (mon_b.width as usize, mon_b.height as usize);
            let allowed = unix_monitor_allows_toast(mon, self.shell.monitor, studio_mon, owner)
                && mw > 0
                && mh > 0;
            let mut active_panes: Vec<(
                usize,
                peerparty_protocol::session::PaneRect,
                Vec<(String, String)>,
            )> = Vec::new();
            let mut hud_panes: Vec<(usize, peerparty_protocol::session::PaneRect)> = Vec::new();
            if allowed {
                for (i, pane_ov) in self.overlay.panes.iter_mut().enumerate() {
                    if pane_monitors.get(i).copied() != Some(mon)
                        || pane_ov.visible
                        || self.instances[i].is_gone()
                    {
                        continue;
                    }
                    let Some(pr) = display_panes
                        .get(i)
                        .copied()
                        .filter(|p| p.width > 0 && p.height > 0)
                    else {
                        continue;
                    };
                    if hud_active && pr.width >= 120 && pr.height >= 60 {
                        hud_panes.push((i, pr));
                    }
                    if pane_ov.overlay.has_toasts() {
                        let list = pane_ov.overlay.toast_list();
                        if !list.is_empty() {
                            active_panes.push((i, pr, list));
                        }
                    }
                }
            }
            let key = unix_monitor_toast_key_with_hud(
                mon_b.width,
                mon_b.height,
                scale,
                &active_panes,
                if hud_panes.is_empty() {
                    None
                } else {
                    hud_tick.map(|t| (t, hud_mode as u8, u8::from(show_graph)))
                },
                use_gpu_egui,
            );
            let changed = self
                .compositor
                .as_mut()
                .is_some_and(|c| c.update_unix_toast_key(mon, key));
            if !changed {
                continue;
            }
            if key.is_none() {
                if let Some(c) = self.compositor.as_ref() {
                    c.set_toast_pixels(mon, None);
                }
                continue;
            }
            if use_gpu_egui {
                let need_snapshot = self
                    .compositor
                    .as_ref()
                    .is_none_or(|c| c.needs_unix_toast_gpu_snapshot(mon));
                let toast_rects: Vec<(usize, peerparty_protocol::session::PaneRect)> =
                    active_panes.iter().map(|&(i, pr, _)| (i, pr)).collect();
                let panes = &mut self.overlay.panes;
                let (layer, mut out_delta, raw_delta_non_empty) =
                    self.perf.unix_toast_gpu.render_monitor(
                        mon_b.width,
                        mon_b.height,
                        scale,
                        time,
                        &hud_panes,
                        perf_snap.as_deref(),
                        &self.perf.pane_fps_caps,
                        global_cap,
                        sync,
                        hud_mode,
                        show_graph,
                        upscale,
                        &toast_rects,
                        |i, ui| panes[i].overlay.toasts_frame(ui),
                        need_snapshot,
                    );
                if let Some(c) = self.compositor.as_mut() {
                    c.set_toast_ui(mon, layer, out_delta);
                    c.mark_unix_toast_gpu_seeded(mon, true);
                    if raw_delta_non_empty {
                        c.invalidate_other_unix_toast_gpu_seeds(mon);
                    }
                } else {
                    out_delta.clear();
                }
                continue;
            }
            // CPU OverlayPixels fallback strictly when the Vulkan swap chain lacks native GPU egui.
            if let Some(c) = self.compositor.as_mut() {
                c.mark_unix_toast_gpu_seeded(mon, false);
            }
            let mut rgba = vec![0u8; mw * mh * 4];
            let mut any_drawn = false;
            if let Some(snap) = perf_snap.as_deref() {
                for &(i, pr) in &hud_panes {
                    let Some(copy) = snap.copies.get(i) else {
                        continue;
                    };
                    let cap = self
                        .perf
                        .pane_fps_caps
                        .get(i)
                        .copied()
                        .flatten()
                        .unwrap_or(global_cap);
                    let tfps = if cap > 0 {
                        f32::from(cap)
                    } else {
                        let hz = copy.monitor_hz.max(30) as f32;
                        match sync {
                            StudioSync::Half => hz * 0.5,
                            StudioSync::Third => hz / 3.0,
                            _ => hz,
                        }
                    };
                    if let Some((ox, oy, _, _)) = self.perf.hud_renderer.rasterize_pane(
                        pr.width, pr.height, scale, time, copy, tfps, hud_mode, show_graph, upscale,
                    ) {
                        blend_canvas_into_monitor_rgba(
                            &mut rgba,
                            mw,
                            mh,
                            self.perf.hud_renderer.canvas(),
                            pr.x + ox,
                            pr.y + oy,
                        );
                        any_drawn = true;
                    }
                }
            }
            for (i, pr, _) in active_panes {
                let p = &mut self.overlay.panes[i];
                p.render.fonts();
                let (w, h) = (pr.width as f32, pr.height as f32);
                let ppp = overlay_render::scale_for(h, scale);
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(w / ppp, h / ppp),
                    )),
                    time: Some(time),
                    ..Default::default()
                };
                p.render.ctx.set_pixels_per_point(ppp);
                let mut area = None;
                let out = p
                    .render
                    .ctx
                    .run_ui(input, |ui| area = p.overlay.toasts_frame(ui));
                p.render.render.textures.apply(out.textures_delta);
                p.render.render.invalidate();
                if let Some(area) = area {
                    let prims = p.render.ctx.tessellate(out.shapes, out.pixels_per_point);
                    let x0 = (area.min.x * ppp).floor().max(0.0);
                    let y0 = (area.min.y * ppp).floor().max(0.0);
                    let cw = ((area.max.x * ppp).ceil() - x0).max(1.0) as usize;
                    let ch = ((area.max.y * ppp).ceil() - y0).max(1.0) as usize;
                    let mut canvas = super::raster::Canvas::new(cw, ch);
                    canvas.clear(egui::Color32::TRANSPARENT);
                    p.render.render.textures.draw(
                        &mut canvas,
                        &prims,
                        out.pixels_per_point,
                        (x0, y0),
                    );
                    blend_canvas_into_monitor_rgba(
                        &mut rgba,
                        mw,
                        mh,
                        &canvas,
                        pr.x + x0 as i32,
                        pr.y + y0 as i32,
                    );
                    any_drawn = true;
                }
            }
            let ov = any_drawn.then(|| {
                std::sync::Arc::new(super::vkblit::OverlayPixels {
                    width: mon_b.width,
                    height: mon_b.height,
                    rgba,
                })
            });
            if let Some(c) = self.compositor.as_ref() {
                c.set_toast_pixels(mon, ov);
            }
        }
    }
}

/// Maps a virtual-desktop pointer position `(x, y)` into pane `r`'s logical egui
/// coordinates (`screen` points at scale `ppp`), scaling if the overlay canvas differs
/// from the physical pane size (e.g. in-game frame rendering).
fn map_desktop_pos_to_pane(
    x: i32,
    y: i32,
    r: Rect,
    canvas: (usize, usize),
    ppp: f32,
    screen: egui::Vec2,
) -> egui::Pos2 {
    let pane_w = (r.right - r.left).max(1) as f32;
    let pane_h = (r.bottom - r.top).max(1) as f32;
    let sx = if canvas.0 > 0 {
        canvas.0 as f32 / pane_w
    } else {
        1.0
    };
    let sy = if canvas.1 > 0 {
        canvas.1 as f32 / pane_h
    } else {
        1.0
    };
    let scale = ppp.max(0.01);
    let px = (x - r.left) as f32 * sx / scale;
    let py = (y - r.top) as f32 * sy / scale;
    egui::pos2(
        px.clamp(0.0, (screen.x - 1.0).max(0.0)),
        py.clamp(0.0, (screen.y - 1.0).max(0.0)),
    )
}

/// Copies or premultiplied source-over blends a pane's BGRA software `canvas` into a
/// monitor-sized premultiplied RGBA8 `dst` buffer at `(pane_x, pane_y)`, clipped safely
/// to `(mon_w, mon_h)`.
#[cfg(any(unix, test))]
fn composite_canvas_into_monitor_rgba(
    dst: &mut [u8],
    mon_w: usize,
    mon_h: usize,
    canvas: &super::raster::Canvas,
    pane_x: i32,
    pane_y: i32,
    blend: bool,
) {
    if mon_w == 0
        || mon_h == 0
        || canvas.w == 0
        || canvas.h == 0
        || canvas.px.len() != canvas.w * canvas.h
        || dst.len() < mon_w * mon_h * 4
    {
        return;
    }
    let sx_start = (-pane_x).max(0) as usize;
    let dx_start = pane_x.max(0) as usize;
    let copy_w = canvas
        .w
        .saturating_sub(sx_start)
        .min(mon_w.saturating_sub(dx_start));
    if copy_w == 0 {
        return;
    }
    for sy in 0..canvas.h {
        let dy = pane_y.saturating_add(sy as i32);
        if dy < 0 || dy as usize >= mon_h {
            continue;
        }
        let dy = dy as usize;
        let src_row = sy * canvas.w + sx_start;
        let dst_row = (dy * mon_w + dx_start) * 4;
        for k in 0..copy_w {
            let px = canvas.px[src_row + k];
            let sa = ((px >> 24) & 0xff) as u8;
            if blend && sa == 0 {
                continue;
            }
            let sb = (px & 0xff) as u8;
            let sg = ((px >> 8) & 0xff) as u8;
            let sr = ((px >> 16) & 0xff) as u8;
            let o = dst_row + k * 4;
            if !blend || sa == 255 || dst[o + 3] == 0 {
                dst[o] = sr;
                dst[o + 1] = sg;
                dst[o + 2] = sb;
                dst[o + 3] = sa;
            } else {
                let inv = 255u16 - u16::from(sa);
                dst[o] = u16::from(sr)
                    .saturating_add((u16::from(dst[o]) * inv + 127) / 255)
                    .min(255) as u8;
                dst[o + 1] = u16::from(sg)
                    .saturating_add((u16::from(dst[o + 1]) * inv + 127) / 255)
                    .min(255) as u8;
                dst[o + 2] = u16::from(sb)
                    .saturating_add((u16::from(dst[o + 2]) * inv + 127) / 255)
                    .min(255) as u8;
                dst[o + 3] = u16::from(sa)
                    .saturating_add((u16::from(dst[o + 3]) * inv + 127) / 255)
                    .min(255) as u8;
            }
        }
    }
}

/// Blits a pane's premultiplied BGRA software overlay `canvas` into a monitor-sized
/// premultiplied RGBA8 `dst` buffer at `(pane_x, pane_y)`, clipped safely to `(mon_w, mon_h)`.
#[cfg(any(unix, test))]
fn blit_canvas_into_monitor_rgba(
    dst: &mut [u8],
    mon_w: usize,
    mon_h: usize,
    canvas: &super::raster::Canvas,
    pane_x: i32,
    pane_y: i32,
) {
    composite_canvas_into_monitor_rgba(dst, mon_w, mon_h, canvas, pane_x, pane_y, false);
}

/// Whether monitor `mon` may composite lightweight corner toasts on its Linux Vulkan
/// output (suppressed whenever `ShellUi`, `LayoutStudio`, or a Compact Overlay owns `mon`).
#[cfg(any(unix, test))]
fn unix_monitor_allows_toast(
    mon: usize,
    shell_monitor: Option<usize>,
    studio_monitor: Option<usize>,
    overlay_owner: Option<OverlayOwner>,
) -> bool {
    shell_monitor != Some(mon) && studio_monitor != Some(mon) && overlay_owner.is_none()
}

/// Native GPU `egui` renderer for Linux/SteamOS Performance HUDs and corner toasts.
/// Tessellates all active panes' HUDs and toasts for a monitor into a single lightweight
/// `EguiLayer` + incremental `TexturesDelta`, avoiding full-monitor CPU RGBA8 allocations.
#[cfg(any(unix, test))]
#[derive(Default)]
pub(super) struct UnixToastHudRenderer {
    ctx: egui::Context,
    fonts_ready: bool,
    tex_cache: gpu_egui::EguiTextureCache,
}

#[cfg(any(unix, test))]
impl UnixToastHudRenderer {
    pub(super) fn render_monitor(
        &mut self,
        mon_w: u32,
        mon_h: u32,
        scale: f32,
        time: f64,
        hud_panes: &[(usize, peerparty_protocol::session::PaneRect)],
        perf_snap: Option<&perf::PerfSnapshot>,
        pane_fps_caps: &[Option<u16>],
        global_cap: u16,
        sync: StudioSync,
        hud_mode: perf::PerfHudMode,
        show_graph: bool,
        upscale: bool,
        toast_panes: &[(usize, peerparty_protocol::session::PaneRect)],
        mut paint_toast: impl FnMut(usize, &mut egui::Ui) -> Option<egui::Rect>,
        need_snapshot: bool,
    ) -> (Option<gpu_egui::EguiLayer>, egui::TexturesDelta, bool) {
        if mon_w == 0 || mon_h == 0 || (hud_panes.is_empty() && toast_panes.is_empty()) {
            return (None, egui::TexturesDelta::default(), false);
        }
        if !self.fonts_ready {
            crate::ui::theme::apply(&self.ctx);
            self.fonts_ready = true;
        }
        let ppp =
            ((mon_h as f32 / 900.0).clamp(0.85, 2.0) * scale.clamp(0.75, 1.5)).clamp(0.75, 2.5);
        let mon_rect = egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(mon_w as f32 / ppp, mon_h as f32 / ppp),
        );
        let mut raw = egui::RawInput {
            screen_rect: Some(mon_rect),
            time: Some(time),
            ..Default::default()
        };
        raw.viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(ppp);
        self.ctx.set_pixels_per_point(ppp);

        let mut any_drawn = false;
        let out = self.ctx.run_ui(raw, |ui| {
            if let Some(snap) = perf_snap {
                for &(i, pr) in hud_panes {
                    let Some(copy) = snap.copies.get(i) else {
                        continue;
                    };
                    let pane_pt = egui::Rect::from_min_size(
                        egui::pos2(pr.x as f32 / ppp, pr.y as f32 / ppp),
                        egui::vec2(pr.width as f32 / ppp, pr.height as f32 / ppp),
                    )
                    .intersect(mon_rect);
                    if !pane_pt.is_positive() {
                        continue;
                    }
                    let cap = pane_fps_caps
                        .get(i)
                        .copied()
                        .flatten()
                        .unwrap_or(global_cap);
                    let tfps = if cap > 0 {
                        f32::from(cap)
                    } else {
                        let hz = copy.monitor_hz.max(30) as f32;
                        match sync {
                            StudioSync::Half => hz * 0.5,
                            StudioSync::Third => hz / 3.0,
                            _ => hz,
                        }
                    };
                    let max_w = (pane_pt.width() - 16.0).clamp(96.0, 340.0);
                    let max_h = (pane_pt.height() - 16.0).clamp(32.0, 200.0);
                    let painter = ui.painter().with_clip_rect(pane_pt);
                    let drawn = perf_hud::paint_pane_osd(
                        &painter,
                        pane_pt.min + egui::vec2(10.0, 10.0),
                        max_w,
                        max_h,
                        copy,
                        tfps,
                        hud_mode,
                        show_graph,
                        upscale,
                        1.0,
                        false,
                    );
                    if drawn != egui::Rect::NOTHING && drawn.width() >= 4.0 && drawn.height() >= 4.0
                    {
                        any_drawn = true;
                    }
                }
            }
            for &(i, pr) in toast_panes {
                let pane_pt = egui::Rect::from_min_size(
                    egui::pos2(pr.x as f32 / ppp, pr.y as f32 / ppp),
                    egui::vec2(pr.width as f32 / ppp, pr.height as f32 / ppp),
                )
                .intersect(mon_rect);
                if !pane_pt.is_positive() {
                    continue;
                }
                let mut pane_ui = ui.new_child(egui::UiBuilder::new().max_rect(pane_pt));
                pane_ui.set_clip_rect(pane_pt);
                if paint_toast(i, &mut pane_ui).is_some() {
                    any_drawn = true;
                }
            }
        });

        let raw_delta_non_empty = !out.textures_delta.is_empty();
        let mut out_delta = if need_snapshot {
            self.tex_cache.snapshot_delta()
        } else {
            egui::TexturesDelta::default()
        };
        self.tex_cache.apply_delta(out.textures_delta.clone());
        out_delta.append(out.textures_delta);

        let layer = if any_drawn {
            let shapes = self.ctx.tessellate(out.shapes, out.pixels_per_point);
            (!shapes.is_empty()).then_some(gpu_egui::EguiLayer {
                shapes,
                pixels_per_point: out.pixels_per_point,
            })
        } else {
            None
        };
        (layer, out_delta, raw_delta_non_empty)
    }
}

/// Computes a stable cache key for a monitor's active Unix corner toasts, or `None` when
/// no pane on that monitor has visible corner toasts to composite.
#[cfg(any(unix, test))]
#[cfg_attr(unix, allow(dead_code))]
fn unix_monitor_toast_key(
    mon_w: u32,
    mon_h: u32,
    overlay_scale: f32,
    panes: &[(
        usize,
        peerparty_protocol::session::PaneRect,
        Vec<(String, String)>,
    )],
) -> Option<u64> {
    unix_monitor_toast_key_with_hud(mon_w, mon_h, overlay_scale, panes, None, true)
}

/// Computes a stable cache key for a monitor's active Unix corner toasts, optional
/// 2 Hz performance HUD tick `(tick_bucket, hud_mode, show_graph)`, and rendering path
/// (`use_gpu_egui` vs CPU `OverlayPixels` fallback).
#[cfg(any(unix, test))]
fn unix_monitor_toast_key_with_hud(
    mon_w: u32,
    mon_h: u32,
    overlay_scale: f32,
    panes: &[(
        usize,
        peerparty_protocol::session::PaneRect,
        Vec<(String, String)>,
    )],
    hud_tag: Option<(u64, u8, u8)>,
    use_gpu_egui: bool,
) -> Option<u64> {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    if mon_w == 0 || mon_h == 0 || (panes.is_empty() && hud_tag.is_none()) {
        return None;
    }
    let mut h = DefaultHasher::new();
    mon_w.hash(&mut h);
    mon_h.hash(&mut h);
    ((overlay_scale * 1000.0) as u32).hash(&mut h);
    hud_tag.hash(&mut h);
    use_gpu_egui.hash(&mut h);
    for (idx, pr, list) in panes {
        idx.hash(&mut h);
        pr.x.hash(&mut h);
        pr.y.hash(&mut h);
        pr.width.hash(&mut h);
        pr.height.hash(&mut h);
        list.hash(&mut h);
    }
    Some(h.finish())
}

/// Premultiplied source-over blits a pane's BGRA software toast `canvas` into a
/// monitor-sized premultiplied RGBA8 `dst` buffer at `(pane_x, pane_y)`, clipping safely
/// to `(mon_w, mon_h)` and preserving any underlying pane's non-transparent pixels.
#[cfg(any(unix, test))]
fn blend_canvas_into_monitor_rgba(
    dst: &mut [u8],
    mon_w: usize,
    mon_h: usize,
    canvas: &super::raster::Canvas,
    pane_x: i32,
    pane_y: i32,
) {
    composite_canvas_into_monitor_rgba(dst, mon_w, mon_h, canvas, pane_x, pane_y, true);
}

#[cfg(test)]
mod overlay_unit_tests {
    use super::*;

    #[test]
    fn map_desktop_pos_to_pane_handles_secondary_monitor_offset_and_dpi() {
        let r = Rect {
            left: 1920,
            top: 100,
            right: 2880,
            bottom: 1180,
        };
        let screen = egui::vec2(640.0, 720.0);
        // 960x1080 pane at ppp=1.5 -> 640x720 logical points.
        let pos = map_desktop_pos_to_pane(1920 + 480, 100 + 540, r, (960, 1080), 1.5, screen);
        assert!((pos.x - 320.0).abs() < 0.01);
        assert!((pos.y - 360.0).abs() < 0.01);
        // Out-of-pane coordinates clamp cleanly inside the pane's screen bounds.
        let clamped = map_desktop_pos_to_pane(0, 5000, r, (960, 1080), 1.5, screen);
        assert_eq!(clamped, egui::pos2(0.0, 719.0));
    }

    #[test]
    fn blit_canvas_into_monitor_rgba_swizzles_bgra_and_clips_bounds() {
        let mut canvas = super::super::raster::Canvas::new(2, 2);
        // BGRA u32: 0xAA_RR_GG_BB
        canvas.px = vec![0xFF_11_22_33, 0x80_44_55_66, 0xCC_77_88_99, 0x40_AA_BB_CC];
        let mut dst = vec![0u8; 4 * 3 * 4];
        // Blit at (3, 1) so right column clips cleanly against mon_w=4.
        blit_canvas_into_monitor_rgba(&mut dst, 4, 3, &canvas, 3, 1);
        let p0 = (4 + 3) * 4;
        assert_eq!(&dst[p0..p0 + 4], &[0x11, 0x22, 0x33, 0xFF]);
        let p1 = (2 * 4 + 3) * 4;
        assert_eq!(&dst[p1..p1 + 4], &[0x77, 0x88, 0x99, 0xCC]);
        // Untouched pixel stays transparent.
        assert_eq!(&dst[0..4], &[0, 0, 0, 0]);
    }

    #[test]
    fn unix_monitor_allows_toast_suppresses_only_monitors_with_active_overlays() {
        // ShellUi on Monitor 0 suppresses Monitor 0 but allows cross-monitor toasts on Monitor 1.
        assert!(!unix_monitor_allows_toast(0, Some(0), None, None));
        assert!(unix_monitor_allows_toast(1, Some(0), None, None));
        // Standalone LayoutStudio on Monitor 1 suppresses Monitor 1 only.
        assert!(unix_monitor_allows_toast(0, None, Some(1), None));
        assert!(!unix_monitor_allows_toast(1, None, Some(1), None));
        // Compact Overlay on Monitor 1 suppresses Monitor 1.
        assert!(!unix_monitor_allows_toast(
            1,
            None,
            None,
            Some(OverlayOwner::Pane(1))
        ));
        // With no overlays open, toasts are allowed.
        assert!(unix_monitor_allows_toast(0, None, None, None));
    }

    #[test]
    fn unix_monitor_toast_key_tracks_changes_and_expiry() {
        let pane = peerparty_protocol::session::PaneRect {
            x: 0,
            y: 0,
            width: 960,
            height: 1080,
        };
        assert_eq!(unix_monitor_toast_key(1920, 1080, 1.0, &[]), None);
        assert_eq!(
            unix_monitor_toast_key(
                0,
                1080,
                1.0,
                &[(1, pane, vec![("VSync updated".into(), "On".into())])]
            ),
            None
        );
        let k1 = unix_monitor_toast_key(
            1920,
            1080,
            1.0,
            &[(1, pane, vec![("VSync updated".into(), "On".into())])],
        );
        let k2 = unix_monitor_toast_key(
            1920,
            1080,
            1.0,
            &[(1, pane, vec![("VSync updated".into(), "On".into())])],
        );
        let k3 = unix_monitor_toast_key(
            1920,
            1080,
            1.0,
            &[(1, pane, vec![("VSync updated".into(), "Off".into())])],
        );
        assert!(k1.is_some());
        assert_eq!(k1, k2);
        assert_ne!(k1, k3);
        let k_gpu = unix_monitor_toast_key_with_hud(1920, 1080, 1.0, &[], Some((1, 2, 1)), true);
        let k_cpu = unix_monitor_toast_key_with_hud(1920, 1080, 1.0, &[], Some((1, 2, 1)), false);
        assert!(k_gpu.is_some() && k_cpu.is_some());
        assert_ne!(
            k_gpu, k_cpu,
            "switching between GPU egui and CPU fallback must invalidate toast key"
        );
    }

    #[test]
    fn unix_toast_hud_renderer_tessellates_hud_and_toasts_with_cached_textures() {
        let mut renderer = UnixToastHudRenderer::default();
        let pane0 = peerparty_protocol::session::PaneRect {
            x: 0,
            y: 0,
            width: 960,
            height: 1080,
        };
        let pane1 = peerparty_protocol::session::PaneRect {
            x: 960,
            y: 0,
            width: 960,
            height: 1080,
        };
        let snap = perf::PerfSnapshot {
            copies: vec![perf::CopyPerf {
                index: 0,
                name: "Player 1".into(),
                pid: 1001,
                gone: false,
                fps: 60.0,
                frame_ms: 16.6,
                fps_1pct_low: 57.5,
                frame_ms_p99: 17.4,
                pacing_jitter_ms: 0.3,
                cpu_pct: 22.0,
                gpu_pct: Some(55.0),
                vram_mib: Some(2048),
                ram_mib: 3072,
                threads: 16,
                capture: perf::CaptureKind::GpuShared,
                api: "vulkan".into(),
                viewport: (960, 1080),
                render_scale: 100,
                monitor: 0,
                monitor_hz: 60,
                fps_history: vec![60.0, 59.8, 60.0],
                frame_ms_history: vec![16.6, 16.7, 16.6],
            }],
            ..Default::default()
        };
        let mut ov = ui::Overlay::new("Test".into());
        ov.toast("Controller connected", "Assigned to Player 2");

        // First render emits tessellated HUD + toast shapes and uploads the initial font atlas.
        let (layer1, mut delta1, raw_non_empty1) = renderer.render_monitor(
            1920,
            1080,
            1.0,
            1.0,
            &[(0, pane0)],
            Some(&snap),
            &[None],
            0,
            StudioSync::Full,
            perf::PerfHudMode::Full,
            true,
            true,
            &[(1, pane1)],
            |_, ui| ov.toasts_frame(ui),
            true,
        );
        let d1_non_empty = !delta1.is_empty();
        delta1.clear();
        assert!(
            layer1.as_ref().is_some_and(|l| !l.shapes.is_empty()),
            "initial GPU HUD+toast layer has shapes"
        );
        assert!(
            d1_non_empty && raw_non_empty1,
            "initial render uploads font atlas"
        );

        // Second pass lets egui's deferred `set_fonts` atlas settle; subsequent steady-state
        // ticks on an already-seeded monitor must emit zero texture uploads.
        let (_, mut settle_delta, _) = renderer.render_monitor(
            1920,
            1080,
            1.0,
            1.25,
            &[(0, pane0)],
            Some(&snap),
            &[None],
            0,
            StudioSync::Full,
            perf::PerfHudMode::Full,
            true,
            true,
            &[(1, pane1)],
            |_, ui| ov.toasts_frame(ui),
            false,
        );
        settle_delta.clear();

        let (layer2, mut delta2, raw_non_empty2) = renderer.render_monitor(
            1920,
            1080,
            1.0,
            1.5,
            &[(0, pane0)],
            Some(&snap),
            &[None],
            0,
            StudioSync::Full,
            perf::PerfHudMode::Full,
            true,
            true,
            &[(1, pane1)],
            |_, ui| ov.toasts_frame(ui),
            false,
        );
        let d2_empty = delta2.is_empty();
        delta2.clear();
        assert!(layer2.as_ref().is_some_and(|l| !l.shapes.is_empty()));
        assert!(
            d2_empty && !raw_non_empty2,
            "steady-state tick emits zero texture uploads"
        );

        // Requesting a snapshot (new/recreated monitor) re-emits the cached font atlas cleanly.
        let (layer3, mut delta3, _) = renderer.render_monitor(
            1920,
            1080,
            1.0,
            2.0,
            &[(0, pane0)],
            Some(&snap),
            &[None],
            0,
            StudioSync::Full,
            perf::PerfHudMode::Compact,
            false,
            true,
            &[],
            |_, _| None,
            true,
        );
        let d3_non_empty = !delta3.is_empty();
        delta3.clear();
        assert!(layer3.as_ref().is_some_and(|l| !l.shapes.is_empty()));
        assert!(
            d3_non_empty,
            "snapshot request re-emits canonical font atlas"
        );

        // Empty HUD + no active toasts produces None cleanly.
        let (empty_layer, mut empty_delta, _) = renderer.render_monitor(
            1920,
            1080,
            1.0,
            2.5,
            &[],
            None,
            &[],
            0,
            StudioSync::Full,
            perf::PerfHudMode::Off,
            false,
            true,
            &[],
            |_, _| None,
            false,
        );
        assert!(empty_layer.is_none());
        assert!(empty_delta.is_empty());
        empty_delta.clear();
    }

    #[test]
    fn blend_canvas_into_monitor_rgba_preserves_underlying_pixels_and_blends_alpha() {
        let mut dst = vec![0u8; 2 * 2 * 4];
        // Pre-fill pixel (0, 0) with opaque blue RGBA.
        dst[0..4].copy_from_slice(&[0, 0, 200, 255]);
        let mut canvas = super::super::raster::Canvas::new(2, 1);
        // Pixel 0: fully transparent (should preserve underlying blue).
        // Pixel 1: opaque red in BGRA u32 (0xFF_E0_10_20).
        canvas.px = vec![0x00_00_00_00, 0xFF_E0_10_20];
        blend_canvas_into_monitor_rgba(&mut dst, 2, 2, &canvas, 0, 0);
        assert_eq!(&dst[0..4], &[0, 0, 200, 255]);
        assert_eq!(&dst[4..8], &[0xE0, 0x10, 0x20, 255]);
        // Semi-transparent white (premultiplied ~50% alpha: 0x80_80_80_80) over pixel (0, 0).
        let mut half = super::super::raster::Canvas::new(1, 1);
        half.px = vec![0x80_80_80_80];
        blend_canvas_into_monitor_rgba(&mut dst, 2, 2, &half, 0, 0);
        assert_eq!(dst[0], 0x80);
        assert_eq!(dst[1], 0x80);
        assert!(dst[2] > 200);
        assert_eq!(dst[3], 255);
    }
}
