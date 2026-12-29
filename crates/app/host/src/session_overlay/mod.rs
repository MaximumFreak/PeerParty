use std::time::{Duration, Instant};

use peerparty_protocol::ipc::HostMsg;

use super::*;
use peerparty_display::desktop;
use peerparty_input::pad;
use peerparty_overlay as ui;

pub(super) mod input;
pub(super) mod lifecycle;
pub(super) mod render;
pub(super) mod toasts;
#[cfg(any(unix, test))]
pub(crate) mod unix_toast_hud;

#[cfg(test)]
mod tests;

#[cfg(unix)]
pub(crate) use unix_toast_hud::UnixToastHudRenderer;

/// Summary of settings hot-reloaded from `ui.json` during an active session.
pub(super) struct PrefsReload {
    pub what: Vec<&'static str>,
    pub auto_accept_changed: bool,
}

impl PrefsState {
    /// Settings changed in the launcher window while the game runs (ui.json, looked at
    /// about once a second): the overlay showing, its size and button pictures, what
    /// opens it, notifications and accepting invites apply at once. Only what changed in
    /// the file is taken, so a `--set` or environment answer for this run stays until
    /// that very setting is changed.
    pub(super) fn reload(&mut self) -> Option<PrefsReload> {
        if self.file_checked.elapsed() < Duration::from_secs(1) {
            return None;
        }
        self.file_checked = Instant::now();
        let m = peerparty_rt::store::Settings::modified();
        if m.is_none() || m == self.file_seen {
            return None;
        }
        let loaded = peerparty_rt::store::Settings::load();
        if loaded.unread {
            return None;
        }
        self.file_seen = m;
        let now = loaded.prefs.effective_for(&loaded.options(&self.key));
        let was = std::mem::replace(&mut self.file_prefs, now.clone());
        let mut p = (*self.current).clone();
        let mut what = Vec::new();
        macro_rules! take {
            ($($f:ident),*) => {$(
                if now.$f != was.$f && p.$f != now.$f {
                    p.$f = now.$f.clone();
                    what.push(stringify!($f));
                }
            )*};
        }
        macro_rules! take_ui {
            ($($f:ident),*) => {$(
                if now.ui.$f != was.ui.$f && p.ui.$f != now.ui.$f {
                    p.ui.$f = now.ui.$f;
                    what.push(stringify!($f));
                }
            )*};
        }
        take!(
            overlay,
            overlay_scale,
            glyphs,
            hotkeys,
            auto_accept,
            perf_hud
        );
        take_ui!(toasts, perf_hud_graph);
        if what.is_empty() {
            return None;
        }
        let auto_accept_changed = p.auto_accept != self.current.auto_accept;
        self.set(p);
        Some(PrefsReload {
            what,
            auto_accept_changed,
        })
    }

    /// Sends the overlay settings that the hook in `inst` acts on.
    pub(super) fn send_settings(&self, inst: &InstanceConn) {
        inst.send(&HostMsg::Set {
            key: "auto_accept".into(),
            value: if self.current.auto_accept {
                "auto"
            } else {
                "ask"
            }
            .into(),
        });
    }

    /// Applies settings edited inside the embedded UI (`before -> after`) without
    /// clobbering per-game or CLI `--set` overrides active for this session, forwarding
    /// changed runtime toggles to live hook instances.
    pub(super) fn apply_sync(&mut self, before: Prefs, after: Prefs, instances: &[InstanceConn]) {
        self.edit_if(|prefs| {
            let mut changed = false;
            macro_rules! sync_field {
                ($f:ident) => {
                    if after.$f != before.$f && prefs.$f != after.$f {
                        prefs.$f = after.$f.clone();
                        changed = true;
                    }
                };
            }
            macro_rules! sync_ui_field {
                ($f:ident) => {
                    if after.ui.$f != before.ui.$f && prefs.ui.$f != after.ui.$f {
                        prefs.ui.$f = after.ui.$f;
                        changed = true;
                    }
                };
            }
            sync_field!(name);
            sync_field!(other_name);
            sync_field!(third_name);
            sync_field!(fourth_name);
            sync_field!(extra_names);
            sync_field!(room);
            sync_field!(public);
            sync_field!(public_name);
            sync_field!(public_voice);
            sync_field!(internet);
            sync_field!(auto_accept);
            sync_field!(voice);
            sync_ui_field!(effects);
            sync_field!(language);
            sync_field!(overlay);
            sync_field!(overlay_scale);
            sync_field!(glyphs);
            sync_field!(hotkeys);
            sync_ui_field!(toasts);
            sync_field!(perf_hud);
            sync_ui_field!(perf_hud_graph);
            changed
        });

        self.mark_file_synced(after.clone());

        if after.ui.effects != before.ui.effects {
            peerparty_ui_kit::theme::set_effects(self.current.ui.effects);
        }
        if after.language != before.language {
            peerparty_rt::i18n::set(&self.current.language);
        }
        if after.room != before.room {
            let val = self.current.room.clone();
            for inst in instances.iter().filter(|c| !c.is_gone()) {
                inst.send(&HostMsg::Set {
                    key: "room".into(),
                    value: val.clone(),
                });
            }
        }
        if after.public != before.public {
            let val = if self.current.public { "1" } else { "0" };
            for inst in instances.iter().filter(|c| !c.is_gone()) {
                inst.send(&HostMsg::Set {
                    key: "public".into(),
                    value: val.into(),
                });
            }
        }
        if after.internet != before.internet {
            let val = if self.current.internet { "1" } else { "0" };
            for inst in instances.iter().filter(|c| !c.is_gone()) {
                inst.send(&HostMsg::Set {
                    key: "internet".into(),
                    value: val.into(),
                });
            }
        }
        if after.auto_accept != before.auto_accept {
            let val = if self.current.auto_accept {
                "auto"
            } else {
                "ask"
            };
            for inst in instances.iter().filter(|c| !c.is_gone()) {
                inst.send(&HostMsg::Set {
                    key: "auto_accept".into(),
                    value: val.into(),
                });
            }
        }
        if after.name != before.name && !self.current.name.trim().is_empty() {
            let val = self.current.name.clone();
            if let Some(inst) = instances.first().filter(|c| !c.is_gone()) {
                inst.send(&HostMsg::Set {
                    key: "name".into(),
                    value: val,
                });
            }
        }
        if after.voice != before.voice {
            let val = if self.current.voice { "on" } else { "off" };
            for inst in instances.iter().filter(|c| !c.is_gone()) {
                inst.send(&HostMsg::Set {
                    key: "voice".into(),
                    value: val.into(),
                });
            }
        }
    }
}

/// Typed outcome returned by `FirewallState::poll`.
pub(super) enum FirewallTickEffect {
    Fixed {
        message: String,
        ok: bool,
    },
    Checked {
        row: Option<ui::Firewall>,
        newly_blocked: bool,
    },
}

impl FirewallState {
    /// Checks Windows Firewall for the game now and then (only while PeerParty's engine
    /// runs in it), updating `self.status` and returning any UI notification to route.
    pub(super) fn poll(&mut self, lan_unreachable: bool) -> Option<FirewallTickEffect> {
        match self.watcher.tick(lan_unreachable) {
            Some(FirewallEvent::Fixed { message, ok }) => {
                Some(FirewallTickEffect::Fixed { message, ok })
            }
            Some(FirewallEvent::Checked {
                verdict,
                newly_blocked,
            }) => {
                let row = firewall_row(&verdict);
                self.status.set(row.clone());
                Some(FirewallTickEffect::Checked { row, newly_blocked })
            }
            None => None,
        }
    }
}

impl OverlayController {
    /// Where copy `i`'s overlay opens by itself (`Overlay::landing`), with its session's
    /// players known first.
    pub(super) fn landing(&mut self, i: usize, seats: Option<ui::Seats>) -> Page {
        let Some(pane) = self.panes.get_mut(i) else {
            return Page::Players;
        };
        pane.overlay.seats = seats;
        pane.overlay.landing()
    }

    /// Earliest active chord-hold or pad-release timer across all panes.
    pub(super) fn idle_deadline(&self) -> Option<Instant> {
        let mut earliest: Option<Instant> = None;
        let mut fold = |at: Instant| {
            earliest = Some(earliest.map_or(at, |cur| cur.min(at)));
        };
        let chord_hold = if is_couch_session() {
            COUCH_CHORD_HOLD
        } else {
            CHORD_HOLD
        };
        for p in &self.panes {
            if let ChordState::Holding { since } = p.nav.chord {
                fold(since + chord_hold);
            }
            if !p.visible
                && let Some(since) = p.nav.pads_held
            {
                fold(since + PADS_HELD_MAX);
            }
        }
        earliest
    }

    /// The buttons down when copy `i`'s overlay closed: once they're up, the game gets
    /// its controllers back. While it's open, the ones down when it opened: once they're
    /// up, the game's HID controllers are held at a report with them up.
    pub(super) fn release_pads(&mut self, i: usize, pad: u32, inst: &InstanceConn) {
        let Some(pane) = self.panes.get_mut(i) else {
            return;
        };
        let Some(since) = pane.nav.pads_held else {
            return;
        };
        if pads_let_go(pad, since, Instant::now()) {
            pane.nav.pads_held = None;
            inst.send(&HostMsg::PadsHeld { on: false });
        }
    }

    /// The hotkeys that open the overlay in this game: the ones that are on, but not one
    /// a store overlay loaded in the game opens on too (`usable_hotkeys`). In a
    /// split-screen session PeerParty's compositor window holds the foreground, so no
    /// store overlay opens on its hotkey.
    pub(super) fn hotkeys(
        &self,
        prefs: &Prefs,
        focus: usize,
        has_compositor: bool,
    ) -> [(bool, u32); 4] {
        let hk = &prefs.hotkeys;
        let foreign: &[String] = if has_compositor {
            &[]
        } else {
            self.panes
                .get(focus)
                .map_or(&[], |p| p.overlay.state.foreign.as_slice())
        };
        let pad_opens =
            guide_opens(prefs) || effective_chord(prefs, is_couch_session()).count_ones() >= 2;
        let on = usable_hotkeys(
            [hk.shift_tab, hk.shift_f3, hk.shift_f1, hk.shift_f2],
            foreign,
            pad_opens,
        );
        [
            (on[0], VK_TAB),
            (on[1], VK_F3),
            (on[2], VK_F1),
            (on[3], VK_F2),
        ]
    }

    /// The first hotkey that is on but left to a store's overlay in this game, with
    /// that store's name.
    pub(super) fn key_left(
        &self,
        prefs: &Prefs,
        focus: usize,
        has_compositor: bool,
    ) -> Option<(&'static str, &'static str)> {
        let hk = &prefs.hotkeys;
        let on = [hk.shift_tab, hk.shift_f3, hk.shift_f1, hk.shift_f2];
        let usable = self.hotkeys(prefs, focus, has_compositor);
        on.iter()
            .zip(usable.iter())
            .zip(HOTKEY_NAMES.iter().zip(HOTKEY_OWNERS.iter()))
            .find(|&((&is_on, &(is_usable, _)), _)| is_on && !is_usable)
            .map(|(_, (&name, &(_, owner)))| (name, owner))
    }

    /// The hotkeys that are on.
    pub(super) fn key_names(
        &self,
        prefs: &Prefs,
        focus: usize,
        has_compositor: bool,
    ) -> Vec<&'static str> {
        self.hotkeys(prefs, focus, has_compositor)
            .iter()
            .zip(HOTKEY_NAMES)
            .filter(|((on, _), _)| *on)
            .map(|(_, n)| n)
            .collect()
    }

    /// What opens the overlay, for notifications: "Shift+Tab / Shift+F3 or the Home /
    /// Xbox Guide button".
    pub(crate) fn open_hint(&self, prefs: &Prefs, focus: usize, has_compositor: bool) -> String {
        let mut parts = Vec::new();
        let keys = self.key_names(prefs, focus, has_compositor).join(" / ");
        if !keys.is_empty() {
            parts.push(keys);
        }
        if guide_opens(prefs) {
            parts.push(peerparty_rt::t!("overlay.home_button").to_string());
        }
        let chord = effective_chord(prefs, is_couch_session());
        if chord.count_ones() >= 2 {
            parts.push(peerparty_rt::t!(
                "hint.chord_held",
                buttons = pad::names(chord)
            ));
        }
        match parts.split_last() {
            None => peerparty_rt::t!("hint.games_own_button").into(),
            Some((last, [])) => last.clone(),
            Some((last, rest)) => peerparty_rt::t!("hint.or", first = rest.join(", "), last = last),
        }
    }

    /// Concise shortcut hint for the launch-time in-game toast and launching banner,
    /// tailored to couch/handheld vs desktop controller/keyboard setups.
    pub(super) fn overlay_toast_hint(
        &self,
        prefs: &Prefs,
        focus: usize,
        has_compositor: bool,
        pads: &PadFrame,
    ) -> Option<String> {
        let chord = effective_chord(prefs, is_couch_session());
        let has_chord = chord.count_ones() >= 2;
        let has_guide = guide_opens(prefs);
        let keys = self.key_names(prefs, focus, has_compositor).join(" / ");
        let mut parts: Vec<String> = Vec::new();
        if is_couch_session() {
            if has_chord {
                parts.push(peerparty_rt::t!(
                    "hint.chord_held",
                    buttons = pad::names(chord)
                ));
            }
            if has_guide {
                parts.push(peerparty_rt::t!("overlay.home_button").to_string());
            }
            if parts.is_empty() && !keys.is_empty() {
                parts.push(keys);
            }
        } else {
            if !keys.is_empty() {
                parts.push(keys);
            }
            let has_pad = !pads.per.is_empty() || pads.all != 0;
            if has_pad || parts.is_empty() {
                if has_guide {
                    parts.push(peerparty_rt::t!("overlay.home_button").to_string());
                }
                if has_chord {
                    parts.push(peerparty_rt::t!(
                        "hint.chord_held",
                        buttons = pad::names(chord)
                    ));
                }
            }
        }
        match parts.split_last() {
            None => None,
            Some((last, [])) => Some(last.clone()),
            Some((last, rest)) => Some(peerparty_rt::t!(
                "hint.or",
                first = rest.join(", "),
                last = last
            )),
        }
    }

    /// What closes it (besides B), for the overlay's footer. The Home button only opens.
    pub(super) fn close_hint(&self, prefs: &Prefs, focus: usize, has_compositor: bool) -> String {
        let mut parts = self.key_names(prefs, focus, has_compositor);
        parts.push("Esc");
        parts.join(" / ")
    }

    /// Every overlay's footer names what closes it.
    pub(super) fn refresh_hints(&mut self, prefs: &Prefs, focus: usize, has_compositor: bool) {
        let hint = self.close_hint(prefs, focus, has_compositor);
        for p in &mut self.panes {
            if p.overlay.hotkey_hint != hint {
                p.overlay.hotkey_hint = hint.clone();
                p.render.dirty = true;
            }
        }
    }

    /// Pushes a brief non-blocking corner toast to every running pane on monitors other than
    /// `shell_monitor` (rendered by `frame_toasts()` via `c.set_pane_toast(i, ...)` in Layer 1).
    pub(super) fn toast_other_monitors(
        &mut self,
        prefs: &Prefs,
        shell_monitor: Option<usize>,
        instances: &[InstanceConn],
        compositor: Option<&CompositorWindow>,
        title: impl Into<String>,
        detail: impl Into<String>,
    ) {
        if !prefs.ui.toasts {
            return;
        }
        let Some(c) = compositor else {
            return;
        };
        if c.monitors().len() <= 1 {
            return;
        }
        let host_mon = shell_monitor.unwrap_or(0);
        let (title, detail) = (title.into(), detail.into());
        for (i, pane) in self.panes.iter_mut().enumerate() {
            if instances.get(i).is_some_and(|inst| !inst.is_gone()) && c.pane_monitor(i) != host_mon
            {
                pane.overlay.toast(title.clone(), detail.clone());
            }
        }
    }

    /// Shows a one-shot launch-time corner toast teaching players the active button combo /
    /// hotkey to open the PeerParty overlay (once per session, one toast per active monitor).
    pub(super) fn maybe_show_hint_toast(
        &mut self,
        prefs: &Prefs,
        focus: usize,
        shell_active: bool,
        instances: &[InstanceConn],
        compositor: Option<&CompositorWindow>,
        pads: &PadFrame,
    ) {
        if self.hint_shown || !prefs.ui.toasts || shell_active || self.panes.is_empty() {
            return;
        }
        let Some(hint) = self.overlay_toast_hint(prefs, focus, compositor.is_some(), pads) else {
            return;
        };
        self.hint_shown = true;
        let title = peerparty_rt::t!("toast.overlay_menu_title");
        let detail = peerparty_rt::t!("toast.overlay_menu_detail", keys = hint);
        if let Some(c) = compositor {
            let mut seen_mons: Vec<usize> = Vec::new();
            for (i, pane) in self.panes.iter_mut().enumerate() {
                if instances.get(i).is_some_and(|inst| inst.is_gone()) {
                    continue;
                }
                let m = c.pane_monitor(i);
                if !seen_mons.contains(&m) {
                    seen_mons.push(m);
                    pane.overlay.toast(title, detail.clone());
                }
            }
        } else if let Some(pane) = self.panes.first_mut() {
            pane.overlay.toast(title, detail);
        }
    }

    /// Bitmask of monitors whose native OS cursor should be hidden because an overlay
    /// (`ShellUi`, standalone `LayoutStudio`, or a pane's Compact Overlay) renders its
    /// own cursor on that monitor.
    pub(super) fn overlay_owns_mask(
        &self,
        shell: &ShellState,
        compositor: Option<&CompositorWindow>,
        ours: bool,
        hw_shell_cursor: bool,
    ) -> u64 {
        if !ours || self.any_system_overlay() {
            return 0;
        }
        let Some(c) = compositor else {
            return 0;
        };
        let mon_count = c.monitors().len();
        let shell_visible = shell.ui.is_visible();
        let shell_mon = shell.monitor.unwrap_or(0);
        let mut mask = 0u64;
        if shell_visible && (!hw_shell_cursor || !shell.ui.pointer_visible()) && shell_mon < 64 {
            mask |= 1u64 << shell_mon;
        }
        if shell.studio.active {
            let sm = shell.studio.active_monitor.min(mon_count.saturating_sub(1));
            if sm < 64 {
                mask |= 1u64 << sm;
            }
        }
        for (i, pane) in self.panes.iter().enumerate() {
            if pane.visible {
                let pm = c.pane_monitor(i);
                if (!shell_visible || pm != shell_mon) && pm < 64 {
                    mask |= 1u64 << pm;
                }
            }
        }
        mask
    }
}

/// Whether to draw inside copy `inst`'s frames (`draws_inside`).
pub(super) fn use_ingame_for(inst: &InstanceConn, prefs: &Prefs) -> bool {
    draws_inside(
        desktop::DRAWS_OVER_GAMES,
        inst.prefer_ingame,
        &prefs.draw,
        inst.ingame,
        desktop::exclusive_fullscreen,
    )
}
