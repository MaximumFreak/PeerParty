use std::time::Instant;

use peerparty_protocol::ipc::HostMsg;

use super::super::*;

/// Focus and hotkey actions collected during a single `session_tick` pass.
#[derive(Default)]
struct SessionKeyActions {
    focus: Option<usize>,
    keyed: Option<usize>,
    toggle_studio: bool,
    cycle_hud: bool,
    layout_cycled: bool,
}

impl SessionHost {
    /// Clears stale per-monitor overlay ownership and dirties active overlays on any
    /// monitor whose output window was recreated during monitor reconciliation so the
    /// new GPU/swapchain receives a full font-atlas / pixel snapshot on the next frame.
    pub(in super::super) fn reset_recreated_monitor_overlays(
        &mut self,
        recreated: &[usize],
        mon_count: usize,
    ) {
        if self.shell.monitor_overlay_owner.len() > mon_count {
            self.shell.monitor_overlay_owner.truncate(mon_count);
        }
        for &m in recreated {
            if let Some(slot) = self.shell.monitor_overlay_owner.get_mut(m) {
                *slot = None;
            }
            if self.shell.last_gpu_mon == Some(m) || self.shell.monitor == Some(m) {
                if self.shell.last_gpu_mon == Some(m) {
                    self.shell.last_gpu_mon = None;
                }
                self.shell.ui.mark_dirty();
            }
            if self.layout_studio.active && self.layout_studio.active_monitor == m {
                self.layout_studio.mark_dirty();
            }
            #[cfg(unix)]
            if self.studio_last_unix_mon == Some(m) {
                self.studio_last_unix_mon = None;
                if self.layout_studio.active {
                    self.layout_studio.mark_dirty();
                }
            }
            if let Some(c) = self.compositor.as_ref() {
                for (i, p) in self.overlay.panes.iter_mut().enumerate() {
                    if p.visible && c.pane_monitor(i) == m {
                        p.render.dirty = true;
                    }
                }
            }
        }
    }

    /// Remaps `SessionHost` monitor-indexed state (`shell_monitor`, `active_monitor`,
    /// `monitor_overlay_owner`, and GPU/Unix overlay caches) through the `old_m -> Option<new_m>`
    /// table produced by `CompositorWindow::reconcile_monitors_with_names()`.
    /// Returns `(shell_mon_gone, studio_mon_changed)`.
    pub(in super::super) fn apply_monitor_remap(
        &mut self,
        remap: Option<&[Option<usize>]>,
        mon_count: usize,
    ) -> (bool, bool) {
        let max_mon = mon_count.saturating_sub(1);
        let map_mon = |m: usize| -> Option<usize> {
            match remap {
                Some(table) => table.get(m).copied().flatten().filter(|&nm| nm < mon_count),
                None => (m < mon_count).then_some(m),
            }
        };
        if let Some(table) = remap {
            let mut next_owners = vec![None; mon_count];
            for (old_m, owner) in self.shell.monitor_overlay_owner.iter().copied().enumerate() {
                if let Some(new_m) = table
                    .get(old_m)
                    .copied()
                    .flatten()
                    .filter(|&nm| nm < mon_count)
                {
                    next_owners[new_m] = owner;
                }
            }
            self.shell.monitor_overlay_owner = next_owners;
            self.shell.last_gpu_mon = self.shell.last_gpu_mon.and_then(&map_mon);
            #[cfg(unix)]
            {
                self.studio_last_unix_mon = self.studio_last_unix_mon.and_then(&map_mon);
            }
        }
        let shell_mon_gone = if let Some(old_m) = self.shell.monitor {
            if let Some(new_m) = map_mon(old_m) {
                self.shell.monitor = Some(new_m);
                false
            } else {
                self.shell.monitor = None;
                self.shell_active()
            }
        } else {
            false
        };
        let mut studio_changed = false;
        if !shell_mon_gone && self.shell.ui.is_visible() {
            let fallback_mon = self.shell.monitor.unwrap_or(0).min(max_mon);
            let next_active = map_mon(self.shell.ui.studio.active_monitor).unwrap_or(fallback_mon);
            self.shell.ui.studio.active_monitor = next_active;
            self.shell.ui.studio.sync_selected_to_monitor(mon_count);
            self.shell.ui.mark_dirty();
        }
        if self.layout_studio.active {
            let prev = self.layout_studio.active_monitor;
            let next = map_mon(prev).unwrap_or(0).min(max_mon);
            if next != prev {
                self.layout_studio.active_monitor = next;
                studio_changed = true;
            }
            self.layout_studio.sync_selected_to_monitor(mon_count);
        }
        (shell_mon_gone, studio_changed)
    }

    /// A split-screen session's window: a click on a pane focuses its copy, its keys
    /// switch the layout, zoom and focus, and the copies are told their panes when they
    /// changed.
    pub(in super::super) fn session_tick(&mut self) {
        if self.compositor.is_none() {
            return;
        }
        let shell_on = self.shell_active();
        if !self.reconcile_compositor_monitors() {
            return;
        }
        if !self.advance_close_escalation() {
            return;
        }
        let actions = self.poll_session_focus_and_hotkeys(shell_on);
        if actions.layout_cycled {
            self.sync_audio_monitors();
        }
        self.apply_session_focus(actions.focus, actions.keyed);
        self.sync_stale_panes();
        if actions.cycle_hud {
            self.cycle_perf_hud_mode();
        }
        if actions.toggle_studio {
            self.toggle_layout_studio_hotkey();
        }
        self.maintain_compositor_and_notes();
        self.forward_queued_input();
    }

    /// Ticks the compositor's monitor/output reconciliation and refresh-rate tracking.
    /// Returns `false` if `ShellUi`'s host monitor disconnected and the shell was closed
    /// (signaling `session_tick` to return early).
    fn reconcile_compositor_monitors(&mut self) -> bool {
        let poll_monitors = !self.close.is_closing();
        let (reconciled, hz_changed) = {
            let Some(c) = self.compositor.as_mut() else {
                return false;
            };
            let rec = if c.tick_with_poll(poll_monitors) {
                self.panes_stale = true;
                Some((
                    c.take_recreated_outputs(),
                    c.take_monitor_remap(),
                    c.monitors().len(),
                    c.slots().to_vec(),
                ))
            } else {
                None
            };
            (rec, c.take_refresh_hz_changed())
        };
        let mut shell_mon_gone = false;
        let mut studio_mon_changed = false;
        if let Some((recreated, remap, mon_count, slots)) = reconciled {
            self.bump_external_view();
            self.perf.monitor_refresh_at = None;
            if self.shell.ui.is_visible() {
                self.shell.ui.studio.set_slots(slots.clone());
            }
            if self.layout_studio.active {
                self.layout_studio.set_slots(slots);
            }
            let (gone, studio_changed) = self.apply_monitor_remap(remap.as_deref(), mon_count);
            shell_mon_gone = gone;
            studio_mon_changed = studio_changed;
            if !shell_mon_gone && self.shell.ui.is_visible() {
                let max_mon = mon_count.saturating_sub(1);
                let host_mon = self.shell.monitor.unwrap_or(0).min(max_mon);
                let active_mon = self.shell.ui.studio.active_monitor.min(max_mon);
                if let Some(c) = self.compositor.as_mut() {
                    c.set_stage_monitor_on(
                        host_mon,
                        (active_mon != host_mon).then_some(active_mon),
                        &self.instances,
                    );
                }
            }
            self.reset_recreated_monitor_overlays(&recreated, mon_count);
            self.sync_audio_monitors();
        }
        if hz_changed {
            self.perf.monitor_refresh_at = None;
            self.sync_all_fps_caps();
        }
        if shell_mon_gone {
            self.finish_shell_close("monitor disconnected");
            return false;
        }
        if studio_mon_changed {
            self.update_capture();
        }
        true
    }

    /// Advances graceful-close -> force-terminate -> detach escalation for the session.
    /// Returns `false` once remaining copies are detached so `session_tick` exits early.
    fn advance_close_escalation(&mut self) -> bool {
        let Some(c) = self.compositor.as_mut() else {
            return false;
        };
        let window_close = c.take_close_requested();
        let close_all = peerparty_launcher_rt::shell_state::take_close_asked();
        if window_close || close_all {
            let how = if window_close {
                "the session's window was closed"
            } else {
                "Close all in PeerParty's window"
            };
            match *self.close {
                ClosePhase::Idle => {
                    c.close_instances(&self.instances, how);
                    self.close.set(ClosePhase::Waiting {
                        since: Instant::now(),
                    });
                }
                ClosePhase::Waiting { .. } => {
                    // Asked again while they close: ended now.
                    self.close.set(ClosePhase::Escalated { at: Instant::now() });
                    c.terminate_instances(&self.instances, &format!("{how} again while closing"));
                }
                ClosePhase::Escalated { .. } => {}
            }
        } else if let ClosePhase::Waiting { since } = *self.close
            && since.elapsed() >= CLOSE_WAIT
        {
            self.close.set(ClosePhase::Escalated { at: Instant::now() });
            c.terminate_instances(
                &self.instances,
                &format!(
                    "still running {} s after being asked to close",
                    CLOSE_WAIT.as_secs()
                ),
            );
        } else if let ClosePhase::Escalated { at } = *self.close
            && at.elapsed() >= FORCE_CLOSE_WAIT
        {
            c.terminate_instances(
                &self.instances,
                &format!(
                    "still alive {} s after force close; detaching",
                    FORCE_CLOSE_WAIT.as_secs()
                ),
            );
            crate::launch::shell_note(&format!(
                "session: detaching remaining copy(ies) {}s after force close so session can exit",
                FORCE_CLOSE_WAIT.as_secs()
            ));
            for inst in &mut self.instances {
                if !inst.is_gone() {
                    inst.end();
                }
            }
            return false;
        }
        true
    }

    /// Consumes compositor pane clicks and polls `Ctrl+Alt+<key>` split-screen session
    /// hotkeys (layout cycle, zoom toggle, Layout Studio, player focus, and HUD cycle).
    fn poll_session_focus_and_hotkeys(&mut self, shell_on: bool) -> SessionKeyActions {
        let Some(c) = self.compositor.as_mut() else {
            return SessionKeyActions::default();
        };
        let click = c.take_click_with_monitor();
        let clicked_pane = if *self.routing.kbm_off || shell_on {
            None
        } else {
            click.and_then(|(m, x, y)| c.pane_at_on(m, x, y))
        };
        let has_kbm = self
            .routing
            .profiles
            .iter()
            .any(InstanceInputs::wants_shared_kbm_focus);
        let mut actions = SessionKeyActions {
            focus: clicked_pane.filter(|&i| {
                !(has_kbm
                    && self
                        .routing
                        .inputs
                        .get(i)
                        .is_some_and(SlotInput::is_controller))
            }),
            ..Default::default()
        };
        // A focus asked for by Ctrl+Alt+1–9: said in that pane (outside a zoom nothing on
        // screen changes, so the keys seemed to do nothing).
        let ours = c.hwnd() != 0 && desktop::in_front(std::process::id());
        let held = ours || self.instances.iter().any(|i| i.in_front());
        let chord = held && ctrl_alt(down);
        for (k, vk) in SESSION_KEYS.iter().enumerate() {
            let d = chord && down(*vk);
            if d && !self.overlay.nav.session_keys[k] {
                match k {
                    0 => {
                        c.cycle_layout();
                        let text = format!("session: the {} layout", c.layout().as_str());
                        self.instances[*self.focus].send(&HostMsg::Note { text });
                        if self.shell.ui.is_visible() {
                            self.shell.ui.studio.set_slots(c.slots().to_vec());
                        }
                        if self.layout_studio.active {
                            self.layout_studio.set_slots(c.slots().to_vec());
                        }
                        actions.layout_cycled = true;
                        self.panes_stale = true;
                    }
                    1 => {
                        c.set_zoomed(!c.zoomed());
                        let text = if c.zoomed() {
                            format!(
                                "session: player {}'s pane zoomed onto the whole window: its game is told the window's size",
                                c.focused() + 1
                            )
                        } else {
                            format!(
                                "session: back to the {} layout from the zoom",
                                c.layout().as_str()
                            )
                        };
                        crate::launch::note(self.instances[c.focused()].pid, &text);
                        self.panes_stale = true;
                    }
                    20 => {
                        actions.toggle_studio = true;
                    }
                    21 | 22 => {
                        actions.focus = Some(9);
                        actions.keyed = Some(9);
                    }
                    23 | 24 => {
                        let len = self.instances.len();
                        if len > 1 {
                            let step = if k == 24 { 1 } else { len - 1 };
                            for offset in 1..=len {
                                let cand = (*self.focus + offset * step) % len;
                                if !self.instances[cand].is_gone() {
                                    actions.focus = Some(cand);
                                    actions.keyed = Some(cand);
                                    break;
                                }
                            }
                        }
                    }
                    25 => {
                        actions.cycle_hud = true;
                    }
                    n => {
                        let i = (n - 2) % 9;
                        actions.focus = Some(i);
                        actions.keyed = Some(i);
                    }
                }
            }
            self.overlay.nav.session_keys[k] = d;
        }
        actions
    }

    /// Applies a focus change requested by a pane click or `Ctrl+Alt+<n>` hotkey.
    fn apply_session_focus(&mut self, focus: Option<usize>, keyed: Option<usize>) {
        if let Some(i) = keyed {
            let pid = self.instances.get(*self.focus).map_or(0, |inst| inst.pid);
            match self.instances.get(i) {
                Some(inst) if !inst.is_gone() => crate::launch::note(
                    inst.pid,
                    &format!(
                        "session: Ctrl+Alt+{}: player {}'s pane has the keyboard and mouse",
                        i + 1,
                        i + 1
                    ),
                ),
                _ => crate::launch::note(
                    pid,
                    &format!(
                        "session: Ctrl+Alt+{}: there's no player {} in this session",
                        i + 1,
                        i + 1
                    ),
                ),
            }
        }
        if let Some(i) = focus.filter(|&i| i < self.instances.len() && !self.instances[i].is_gone())
        {
            let was_kbm_off = *self.routing.kbm_off;
            if keyed == Some(i) {
                self.routing.kbm_off.set(false);
            }
            if i != *self.focus {
                // `set_focus` updates `c.focus_pane(i)` and activates the pane once; never
                // re-post WM_ACTIVATE on clicks inside the already-focused pane (an
                // activation message arriving while a mouse button is down in SHM causes
                // SDL2 to treat the click as a focus-only click and swallow its release).
                self.set_focus(i);
                self.panes_stale = true;
            } else if keyed == Some(i)
                && was_kbm_off
                && let Some(c) = self.compositor.as_ref()
            {
                c.activate_pane(i, &self.instances);
            }
            if keyed == Some(i) && self.prefs.toasts {
                self.overlay.panes[i].overlay.toast(
                    crate::t!("toast.kbm_here", n = i + 1),
                    crate::t!("toast.kbm_here_detail"),
                );
            }
        }
    }

    /// Refreshes instance windows and pushes updated pane layouts, capture events, FPS
    /// caps, and overlay geometry whenever `panes_stale` is set.
    fn sync_stale_panes(&mut self) {
        for inst in &mut self.instances {
            if inst.refresh_window() {
                self.panes_stale = true;
            }
        }
        if std::mem::take(&mut self.panes_stale) {
            if let Some(c) = self.compositor.as_mut() {
                c.sync_instances(&mut self.instances);
                for (i, inst) in self.instances.iter_mut().enumerate() {
                    if !inst.is_gone() {
                        let ev = c.frame_event_for(i);
                        inst.sync_capture_event(ev.as_deref());
                    }
                }
            }
            self.reconcile_pane_overlay_monitors();
            self.sync_all_fps_caps();
            self.update_capture();
            self.redraw_all();
            self.close_hidden_overlays();
        }
    }

    /// Cycles the in-game Performance HUD mode on `Ctrl+Alt+P` and persists the pref.
    fn cycle_perf_hud_mode(&mut self) {
        let next = perf::PerfHudMode::from_pref(&self.prefs.perf_hud).next();
        self.prefs.edit_if(|p| {
            p.perf_hud = next.as_pref().into();
            true
        });
        self.save_prefs();
        #[cfg(windows)]
        {
            self.perf.hud_gen = None;
        }
        let text = format!(
            "session: Ctrl+Alt+P cycled performance HUD to {}",
            next.as_pref()
        );
        self.cur().send(&HostMsg::Note { text });
        if self.prefs.toasts {
            self.overlay.panes[*self.focus].overlay.toast(
                crate::t!("perf.hud_title"),
                crate::t!("perf.toast_hud_mode", mode = next.label()),
            );
        }
    }

    /// Toggles Layout Studio (or switches `ShellUi` to the Layout tab) on `Ctrl+Alt+L`.
    fn toggle_layout_studio_hotkey(&mut self) {
        if self.shell.ui.is_visible() {
            self.open_layout_studio();
        } else if self.layout_studio.active {
            self.close_layout_studio();
        } else {
            self.open_layout_studio();
        }
    }

    /// Runs compositor maintenance and drains per-pane diagnostic notes into copy logs.
    fn maintain_compositor_and_notes(&mut self) {
        self.scratch.pending.clear();
        self.scratch
            .pending
            .extend(self.stagger.pending_spawns.iter().copied());
        if let Some(c) = self.compositor.as_mut() {
            c.maintain(&self.instances, &self.scratch.pending);
            // What changed in the panes, into each copy's log (a pane whose copy hasn't
            // started yet: player 1's).
            for (i, line) in c.take_notes() {
                if let Some(inst) = self.instances.get(i).or(self.instances.first()) {
                    crate::launch::note(inst.pid, &line);
                }
            }
        }
    }

    /// The keyboard and mouse messages the session's window got, to the focused copy's
    /// window (a click on another pane focuses it). Between ticks too: a game that moves
    /// its cursor by its window's mouse messages got them only every tick (33 ms), in
    /// bursts, and its cursor lagged and stepped behind the mouse.
    pub(in super::super) fn forward_queued_input(&mut self) {
        let overlay_open = self.pane_blocked_by_ui(*self.focus);
        let any_pinned_kb = self.routing.profiles.iter().enumerate().any(|(i, p)| {
            !self.instances.get(i).is_some_and(|inst| inst.is_gone())
                && p.mode != InstanceInputMode::WatchOnly
                && matches!(p.keyboard, KbmDeviceBinding::Pinned(_))
        });
        let focus_kb_shared = self.routing.profiles.get(*self.focus).is_none_or(|p| {
            p.mode != InstanceInputMode::WatchOnly && p.keyboard == KbmDeviceBinding::Shared
        });
        let focus_ms_shared = self.routing.profiles.get(*self.focus).is_none_or(|p| {
            p.mode != InstanceInputMode::WatchOnly && p.mouse == KbmDeviceBinding::Shared
        });
        let forward_kb =
            !overlay_open && !*self.routing.kbm_off && !any_pinned_kb && focus_kb_shared;
        let forward_mouse = !overlay_open
            && !*self.routing.kbm_off
            && !self.multi_mouse_active()
            && focus_ms_shared;
        self.scratch.can_click.clear();
        for i in 0..self.instances.len() {
            self.scratch.can_click.push(self.click_can_focus(i));
        }
        let clicked_focus = match self.compositor.as_mut() {
            Some(c) => c.forward_input(
                *self.focus,
                forward_kb,
                forward_mouse,
                &self.scratch.can_click,
                &self.instances,
            ),
            None => None,
        };
        if let Some(i) = clicked_focus.filter(|&i| {
            i != *self.focus && i < self.instances.len() && !self.instances[i].is_gone()
        }) {
            // `forward_input` already activated pane `i` before posting the button-down
            // message; don't post a second WM_ACTIVATE after the click.
            self.set_focus_inner(i, false);
        }
    }
}
