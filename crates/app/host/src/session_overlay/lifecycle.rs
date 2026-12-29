use std::time::{Duration, Instant};

use eframe::egui;
use peerparty_protocol::ipc::HostMsg;

use super::super::*;
use peerparty_input::pad;
use peerparty_shell_ui as shell_ui;

/// Typed outcome returned by `OverlayController::hide_pane`.
pub(in super::super) struct HidePaneOutcome {
    pub was_open: bool,
    pub cleared_mon: Option<usize>,
}

/// Inputs for `OverlayController::collect_open_triggers`.
pub(in super::super) struct OpenTriggersArgs<'a> {
    pub focus: usize,
    pub shell_active: bool,
    pub prefs: &'a Prefs,
    pub routing: &'a InputRoutingState,
    pub input: &'a mut InputHub,
    pub pads: &'a PadFrame,
    pub pads_logged: &'a mut Option<Vec<String>>,
    pub instances: &'a [InstanceConn],
    pub compositor: Option<&'a CompositorWindow>,
}

/// Inputs for `OverlayController::show_pane`.
pub(in super::super) struct ShowPaneArgs<'a> {
    pub i: usize,
    pub page: Page,
    pub invite_mode: bool,
    pub why: &'a str,
    pub focus: usize,
    pub rect: Option<Rect>,
    pub canvas_size: Option<(usize, usize)>,
    pub pad: u32,
    pub overlay_scale: f32,
    pub inst: &'a InstanceConn,
    pub compositor: Option<&'a mut CompositorWindow>,
}

impl OverlayController {
    /// Opening hotkeys and buttons while the game is in front, for each overlay that's
    /// closed: the keyboard's hotkeys open the focused copy's, a controller's Home or
    /// chord the overlay of the copy it plays.
    pub(in super::super) fn collect_open_triggers(
        &mut self,
        args: OpenTriggersArgs<'_>,
    ) -> Vec<(usize, String, bool, bool)> {
        let OpenTriggersArgs {
            focus,
            shell_active,
            prefs,
            routing,
            input,
            pads,
            pads_logged,
            instances,
            compositor,
        } = args;
        self.nav.diag_keys.latch_all();
        self.nav.diag_home.latch();
        // (copy, what opened it, Home / Guide did, triggered by global KBM hotkey)
        let mut opens: Vec<(usize, String, bool, bool)> = Vec::new();
        let has_comp = compositor.is_some();
        if shell_active {
            // While `ShellUi` or `LayoutStudio` owns the shared keyboard, ignore global
            // KBM opening hotkeys (e.g. `Shift+Tab` closing the shell) and hold the edge
            // latches high so releasing them after close cannot trigger a rising edge.
            let _ = input::take_hotkey();
            self.latch_open_keys();
        } else {
            let shift = down(VK_SHIFT);
            let keys = self.hotkeys(prefs, focus, has_comp);
            // Taken from the game by the keyboard hook (which keeps it from the key state
            // read below), or seen by polling where there's no hook.
            let hit = input::take_hotkey();
            for (k, (on, vk)) in keys.iter().enumerate() {
                let rose = self.nav.keys_down.update(k, down(*vk as i32));
                if *on
                    && ((shift && rose) || hit == Some(*vk))
                    && let Some(&name) = HOTKEY_NAMES.get(k)
                {
                    opens.push((focus, name.to_string(), false, true));
                }
            }
        }
        if let Some(inst_idx) = input.take_overlay_hotkey_instance()
            && inst_idx < self.panes.len()
            && !opens.iter().any(|(i, _, _, _)| *i == inst_idx)
        {
            opens.push((inst_idx, "Shift+Tab".to_string(), false, false));
        }
        let styles = session_loop::focus::pane_styles(
            input,
            routing,
            instances.len(),
            self.panes.len(),
            has_comp,
        );
        for (p, style) in self.panes.iter_mut().zip(styles) {
            p.overlay.style = style;
        }
        if let Some(inst) = instances.get(focus) {
            session_ipc::log_pads(input, pads_logged, inst);
        }
        if guide_opens(prefs) && !pads.homes.is_empty() {
            let split = has_comp && instances.len() > 1;
            let homes: Vec<(Option<usize>, String, bool)> = pads
                .homes
                .iter()
                .map(|(k, name)| {
                    let seated = k
                        .and_then(|k| {
                            routing
                                .instance_for_flat_seat(k)
                                .map(|(inst, _)| inst)
                                .or_else(|| InputRoutingState::instance_for_pad(instances, k))
                        })
                        .is_some();
                    (*k, name.clone(), split && seated)
                })
                .collect();
            let (homes, twins) = real_homes(homes, &mut self.nav.given_home_at, Instant::now());
            if let Some(inst) = instances.get(focus) {
                for name in twins {
                    inst.send(&HostMsg::Note {
                        text: format!("overlay: Home / Guide on {name} came with another player's: the same controller seen twice, so it opens only theirs"),
                    });
                }
            }
            for (k, name) in homes {
                opens.push((
                    routing.pane_for_pad(k, focus, instances, compositor),
                    format!("Home / Guide on {name}"),
                    true,
                    false,
                ));
            }
        }
        let chord = effective_chord(prefs, is_couch_session());
        let chord_on = chord.count_ones() >= 2;
        let chord_hold = if is_couch_session() {
            COUCH_CHORD_HOLD
        } else {
            CHORD_HOLD
        };
        for i in 0..self.panes.len() {
            if instances.get(i).is_none_or(|inst| inst.is_gone())
                || self.panes.get(i).is_none_or(|p| p.visible)
            {
                continue;
            }
            let pad = routing.pane_pad(i, focus, instances, compositor, pads);
            let held = chord_on && pad & chord == chord;
            let Some(pane) = self.panes.get_mut(i) else {
                continue;
            };
            let nav = &mut pane.nav;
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

    /// Opens pane `i`'s overlay state after verifying geometry, returning `true` if
    /// capture state must be refreshed by the host.
    pub(in super::super) fn show_pane(&mut self, args: ShowPaneArgs<'_>) -> bool {
        let ShowPaneArgs {
            i,
            page,
            invite_mode,
            why,
            focus,
            rect,
            canvas_size,
            pad,
            overlay_scale,
            inst,
            compositor,
        } = args;
        let Some(pane) = self.panes.get_mut(i) else {
            return false;
        };
        pane.overlay.open(page, invite_mode);
        if pane.visible {
            pane.render.dirty = true;
            return false;
        }
        let Some((w, h)) = rect.and(canvas_size) else {
            let pid = inst.pid;
            inst.send(&HostMsg::Note {
                text: format!(
                    "overlay: {why} can't open it: no window of the game's (process {pid}) to draw over"
                ),
            });
            return false;
        };
        let ppp = scale_for(h as f32, overlay_scale);
        let p = pane;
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
        platform::clear_pane_toast(compositor, i);
        if i == focus {
            if input::allow_global_key_poll() {
                self.nav.shift = down(VK_SHIFT);
                self.nav.alt = down(VK_MENU);
                self.nav.esc_down.set(down(VK_ESCAPE));
                self.nav.close_keys_down.set_from([
                    down(VK_TAB as i32),
                    down(VK_F3 as i32),
                    down(VK_F1 as i32),
                    down(VK_F2 as i32),
                ]);
            } else {
                self.nav.shift = false;
                self.nav.alt = false;
                self.latch_dismiss_keys();
            }
        }
        inst.send(&HostMsg::Overlay {
            visible: true,
            why: Some(why.to_string()),
            pads_held: held,
        });
        true
    }

    /// Closes pane `i`'s overlay state and clears its GPU Layer 2 if no other UI owns
    /// that monitor.
    pub(in super::super) fn hide_pane(
        &mut self,
        i: usize,
        pad: u32,
        inst: &mut InstanceConn,
        compositor: Option<&CompositorWindow>,
        shell_monitor: Option<usize>,
        studio_active_mon: Option<usize>,
    ) -> HidePaneOutcome {
        let Some(p) = self.panes.get_mut(i) else {
            return HidePaneOutcome {
                was_open: false,
                cleared_mon: None,
            };
        };
        if !p.visible {
            return HidePaneOutcome {
                was_open: false,
                cleared_mon: None,
            };
        }
        p.visible = false;
        // Buttons still held when it closed don't reach the game as a fresh press
        // (`PAD_BUTTONS`).
        p.nav.pad_prev = pad;
        let held = pad & PAD_BUTTONS != 0;
        p.nav.pads_held = held.then(Instant::now);
        p.render.hide_window();
        p.overlay.tip = None;
        let cleared_mon = compositor.and_then(|c| {
            let mon = c.pane_monitor(i);
            let other_open_on_mon = self
                .panes
                .iter()
                .enumerate()
                .any(|(k, pane)| k != i && pane.visible && c.pane_monitor(k) == mon);
            let shell_owns_mon = shell_monitor == Some(mon) || studio_active_mon == Some(mon);
            if !other_open_on_mon && !shell_owns_mon {
                c.clear_overlay_ui(mon);
                Some(mon)
            } else {
                None
            }
        });
        // Keys still held when it closed don't reopen it.
        self.latch_open_keys();
        let _ = input::take_hotkey();
        inst.unseen.reset();
        inst.send(&HostMsg::Overlay {
            visible: false,
            why: None,
            pads_held: held,
        });
        if let Some(f) = inst.frame.as_mut() {
            f.hide();
        }
        HidePaneOutcome {
            was_open: true,
            cleared_mon,
        }
    }

    /// Computes which open pane overlays violate per-monitor exclusivity after a layout
    /// change or monitor disconnect (to be hidden by the caller).
    pub(in super::super) fn conflicting_pane_overlays(
        &self,
        focus: usize,
        compositor: &CompositorWindow,
        shell_mon: Option<usize>,
        studio_mon: Option<usize>,
    ) -> Vec<usize> {
        let mut by_mon: std::collections::BTreeMap<usize, Vec<usize>> =
            std::collections::BTreeMap::new();
        let mut hide = Vec::new();
        for (k, p) in self.panes.iter().enumerate() {
            if !p.visible {
                continue;
            }
            let mon = compositor.pane_monitor(k);
            if shell_mon == Some(mon)
                || studio_mon == Some(mon)
                || compositor.is_companion_monitor(mon)
            {
                hide.push(k);
            } else {
                by_mon.entry(mon).or_default().push(k);
            }
        }
        for panes_on_mon in by_mon.into_values() {
            if panes_on_mon.len() > 1 {
                let Some(&first) = panes_on_mon.first() else {
                    continue;
                };
                let keep = if panes_on_mon.contains(&focus) {
                    focus
                } else {
                    first
                };
                for k in panes_on_mon {
                    if k != keep {
                        hide.push(k);
                    }
                }
            }
        }
        hide
    }

    /// Clears stale `OverlayOwner::Pane(_)` monitor slots and dirties moved visible panes.
    pub(in super::super) fn clear_stale_pane_owners(
        &mut self,
        compositor: &CompositorWindow,
        shell: &mut ShellState,
        studio_active_mon: Option<usize>,
    ) {
        let mon_count = compositor.monitors().len();
        let mut stale: Vec<(usize, Vec<usize>, bool)> = Vec::new();
        for (mon, slot) in shell.monitor_overlay_owner.iter().enumerate() {
            if let Some(OverlayOwner::Pane(pane_idx)) = *slot {
                let still_here = self.panes.get(pane_idx).is_some_and(|p| p.visible)
                    && mon < mon_count
                    && compositor.pane_monitor(pane_idx) == mon;
                if !still_here {
                    let mut dirty_panes = vec![pane_idx];
                    let mut another_open_here = false;
                    for (k, p) in self.panes.iter().enumerate() {
                        if p.visible && compositor.pane_monitor(k) == mon {
                            another_open_here = true;
                            dirty_panes.push(k);
                        }
                    }
                    let should_clear = !another_open_here
                        && !(shell.ui.is_visible() && shell.monitor == Some(mon))
                        && studio_active_mon != Some(mon);
                    stale.push((mon, dirty_panes, should_clear));
                }
            }
        }
        for (mon, dirty_panes, should_clear) in stale {
            if should_clear {
                compositor.clear_overlay_ui(mon);
            }
            shell.set_monitor_overlay_owner(mon, None);
            for pane_idx in dirty_panes {
                if let Some(p) = self.panes.get_mut(pane_idx)
                    && p.visible
                {
                    p.render.dirty = true;
                }
            }
        }
    }

    /// Returns indices of open overlays whose panes are currently hidden (another pane zoomed).
    pub(in super::super) fn hidden_open_panes(&self, compositor: &CompositorWindow) -> Vec<usize> {
        let shown = compositor.display_panes();
        self.panes
            .iter()
            .enumerate()
            .filter(|(i, pane)| {
                pane.visible
                    && shown
                        .get(*i)
                        .is_none_or(|p| p.width <= 100 || p.height <= 100)
            })
            .map(|(i, _)| i)
            .collect()
    }
}

/// Evaluates Quick Access (`...`) and opening triggers to open `ShellUi` or per-pane overlays.
pub(in super::super) fn check_open(host: &mut SessionHost) {
    // Steam Deck Quick Access ("...") button in Desktop Mode (never inside Gamescope,
    // where SteamOS owns "..."): single press opens/toggles the Performance tab.
    let qam_allowed = platform::quick_access_button_allowed();
    let qam_held = qam_allowed
        && (host
            .input
            .pads
            .per
            .iter()
            .copied()
            .fold(host.input.pads.spare, |a, b| a | b)
            & pad::QUICK_ACCESS
            != 0);
    if host.overlay.nav.qam_down.update(qam_held)
        && host.compositor.as_ref().is_some_and(|c| c.hwnd() != 0)
    {
        host.open_shell_on(
            0,
            Some(*host.focus),
            shell_ui::ShellTab::Performance,
            "Quick Access (...) button",
            true,
            false,
        );
        return;
    }

    let opens = host.collect_open_triggers();
    for (i, why, home, from_global_kbm) in opens {
        if let Some((target_mon, panes_on_mon, on_companion)) =
            host.compositor.as_ref().filter(|c| c.hwnd() != 0).map(|c| {
                let m = c.pane_monitor(i);
                let count = host
                    .instances
                    .iter()
                    .enumerate()
                    .filter(|&(k, inst)| !inst.is_gone() && c.pane_monitor(k) == m)
                    .count();
                (m, count, c.is_companion_monitor(m))
            })
        {
            let effective_mon = if on_companion { 0 } else { target_mon };
            // Ignore triggers for panes on the monitor already hosting `ShellUi` (or on
            // the headless Companion Screen when Monitor 0 already hosts `ShellUi`).
            if host.shell_active() && host.shell.monitor == Some(effective_mon) {
                continue;
            }
            // Single-pane Monitor 0, global KBM hotkeys on Monitor 0, SteamOS / couch
            // sessions on any monitor, and panes on the virtual Companion Screen (which
            // has no native OS window for a compact overlay) open the Full Unified Shell
            // (`ShellUi`) on a physical display; desktop secondary monitors and desktop
            // multi-pane monitors open the Per-Pane Compact Overlay so sibling monitors
            // and panes stay unblocked.
            let shell_mon = if on_companion {
                (!host.shell.ui.is_visible()).then_some(0)
            } else {
                should_open_full_shell_on_trigger(
                    host.shell.ui.is_visible(),
                    target_mon,
                    panes_on_mon,
                    from_global_kbm,
                    is_couch_session(),
                )
                .then_some(target_mon)
            };
            if let Some(shell_mon) = shell_mon {
                host.open_shell_on(
                    shell_mon,
                    Some(i),
                    shell_ui::ShellTab::Players,
                    &why,
                    !home,
                    home,
                );
                break;
            }
            // Never open an invisible off-screen compact overlay on the virtual Companion
            // Screen even if `ShellUi` is already open on another physical display.
            if on_companion {
                continue;
            }
            if host.overlay.panes.get(i).is_some_and(|p| p.visible) {
                if !home {
                    host.hide(i);
                }
                continue;
            }
            if home
                && !host.prefs.ui.guide_tip_shown
                && let Some(pane) = host.overlay.panes.get_mut(i)
            {
                pane.overlay.tip = Some(peerparty_rt::t!("toast.gamebar_tip").into());
                host.prefs.edit_if(|p| {
                    p.ui.guide_tip_shown = true;
                    true
                });
                host.save_prefs();
            }
            let page = host.landing(i);
            host.show(i, page, false, &why);
            continue;
        }
        // Already open (Home only opens it), or opened by another way this tick.
        if host.overlay.panes.get(i).is_some_and(|p| p.visible) {
            continue;
        }
        if home
            && !host.prefs.ui.guide_tip_shown
            && let Some(pane) = host.overlay.panes.get_mut(i)
        {
            pane.overlay.tip = Some(peerparty_rt::t!("toast.gamebar_tip").into());
            host.prefs.edit_if(|p| {
                p.ui.guide_tip_shown = true;
                true
            });
            host.save_prefs();
        }
        let page = host.landing(i);
        host.show(i, page, false, &why);
    }
}

/// Game Bar's overlay opened or closed over the game. While it's open the keyboard,
/// mouse and controller go to it; the overlays and Unified Shell stay open underneath
/// (also when the same Guide press opened both) and take them back once Game Bar closes.
pub(in super::super) fn gamebar_changed(host: &mut SessionHost, open: bool) {
    let text = if open {
        "overlay: Game Bar opened over the game; input goes to it"
    } else {
        "overlay: Game Bar closed"
    };
    peerparty_rt::logging::shell_note(&format!(
        "{text} (shell_visible={})",
        host.shell.ui.is_visible()
    ));
    if let Some(cur) = host.cur() {
        cur.send(&HostMsg::Note { text: text.into() });
    }
    if open
        && host.shell.ui.is_visible()
        && host
            .shell
            .opened_by_guide_at
            .is_some_and(|t| t.elapsed() < Duration::from_secs(3))
    {
        host.shell.ui.show_gamebar_tip();
    }
    if !host.overlay.any_open() && !host.shell_active() {
        return;
    }
    host.update_capture();
    if !open {
        if host.shell.ui.is_visible() {
            let pad_btns = host.shell_pad(host.shell.monitor.unwrap_or(0)).buttons;
            host.shell.ui.sync_pad_held(pad_btns);
        }
        for i in 0..host.overlay.panes.len() {
            if host.overlay.panes.get(i).is_some_and(|p| p.visible) {
                let pad = host.pane_pad(i);
                if let Some(p) = host.overlay.panes.get_mut(i) {
                    p.nav.pad_prev = pad;
                    p.render.dirty = true;
                }
            }
        }
    }
}

/// Gamescope's Steam system UI (Steam menu, Quick Access `...` menu, OSK, or Steam
/// Home) opened or closed over the session. While open, all PeerParty UI and game
/// inputs are paused; on close, any buttons still held (e.g. `B` closing the menu)
/// are latched until released so they cannot act in PeerParty or the running games.
pub(in super::super) fn steam_overlay_changed(host: &mut SessionHost, open: bool) {
    let text = if open {
        "overlay: SteamOS menu opened; pausing PeerParty input"
    } else {
        "overlay: SteamOS menu closed; resuming PeerParty input"
    };
    peerparty_rt::logging::shell_note(&format!(
        "{text} (shell_visible={})",
        host.shell.ui.is_visible()
    ));
    host.update_capture();
    if !open {
        if host.shell.ui.is_visible() {
            let pad_btns = host.shell_pad(host.shell.monitor.unwrap_or(0)).buttons;
            host.shell.ui.sync_pad_held(pad_btns);
        }
        if host.shell.studio.active {
            let pad_btns = host.shell_pad(host.shell.studio.active_monitor).buttons;
            host.shell.studio.sync_pad_held(pad_btns);
        }
        for i in 0..host.overlay.panes.len() {
            let pad = host.pane_pad(i);
            if host.overlay.panes.get(i).is_some_and(|p| p.visible) {
                if let Some(p) = host.overlay.panes.get_mut(i) {
                    p.nav.pad_prev = pad;
                    p.nav.repeat.reset();
                    p.render.dirty = true;
                }
            } else if pad != 0
                && let Some(p) = host.overlay.panes.get_mut(i)
            {
                p.nav.pads_held = Some(Instant::now());
                if let Some(inst) = host.instances.get(i) {
                    inst.send(&HostMsg::PadsHeld { on: true });
                }
            }
        }
    }
}
