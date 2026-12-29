use std::time::Instant;

use peerparty_protocol::ipc::HostMsg;

use super::*;
use peerparty_display::desktop;
use peerparty_shell_ui as shell_ui;

#[derive(Default)]
pub(super) struct PerfActionEffects {
    pub(super) panes_stale: bool,
    pub(super) follow_up: Vec<shell_ui::ShellAction>,
    pub(super) toast_other_monitors: Option<(String, String)>,
    pub(super) shell_toast: Option<(String, egui::Color32)>,
    pub(super) studio_dirty: bool,
}

impl PerfState {
    pub(super) fn apply_sync_mode(
        &mut self,
        mode: StudioSync,
        instances: &[InstanceConn],
        mut compositor: Option<&mut CompositorWindow>,
        cur: &InstanceConn,
    ) -> &'static str {
        self.clear_auto_fps_cap("manual VSync change");
        let on = mode.is_on();
        self.sync_frames.set(on);
        match mode {
            StudioSync::Full | StudioSync::Off => {
                if self.fps_cap.sync_divisor() > 1 {
                    self.fps_cap
                        .set(peerparty_rt::launch_types::FpsCap::Display);
                }
            }
            StudioSync::Half => {
                self.fps_cap
                    .set(peerparty_rt::launch_types::FpsCap::Divisor(2));
            }
            StudioSync::Third => {
                self.fps_cap
                    .set(peerparty_rt::launch_types::FpsCap::Divisor(3));
            }
        }
        let interval = if on { self.fps_cap.sync_divisor() } else { 0 };
        if let Some(c) = compositor.as_deref_mut() {
            c.set_sync_interval(interval);
        }
        let comp_ref = compositor.as_deref();
        for (i, inst) in instances.iter().enumerate() {
            inst.set_sync(on);
            let hz = comp_ref.map_or(60, |c| c.pane_refresh_hz(i));
            inst.set_fps_cap(self.effective_fps_cap_for(i), on, hz);
        }
        let msg = match mode {
            StudioSync::Full => "session: VSync set to full display refresh",
            StudioSync::Half => "session: VSync set to 1/2 display refresh",
            StudioSync::Third => "session: VSync set to 1/3 display refresh",
            StudioSync::Off => "session: VSync turned off (copies render at their own frame rate)",
        };
        cur.send(&HostMsg::Note { text: msg.into() });
        match mode {
            StudioSync::Full => "Full refresh",
            StudioSync::Half => "1/2 refresh",
            StudioSync::Third => "1/3 refresh",
            StudioSync::Off => "Off",
        }
    }

    pub(super) fn apply_shell_action(
        &mut self,
        act: shell_ui::ShellAction,
        instances: &[InstanceConn],
        mut compositor: Option<&mut CompositorWindow>,
        prefs: &mut PrefsState,
        cur: &InstanceConn,
    ) -> PerfActionEffects {
        use shell_ui::ShellAction;
        let mut effects = PerfActionEffects::default();
        match act {
            ShellAction::SetSync(mode) => {
                let short = self.apply_sync_mode(mode, instances, compositor, cur);
                effects.toast_other_monitors = Some(("VSync updated".into(), short.into()));
                effects.studio_dirty = true;
            }
            ShellAction::SetFpsCap(cap) => {
                self.apply_fps_cap(cap, instances, compositor, cur, &mut effects);
            }
            ShellAction::SetUpscale(on) => {
                if let Some(c) = compositor.as_deref_mut() {
                    let rs = c.render_scale();
                    c.set_quality(rs, on);
                }
            }
            ShellAction::SetRenderScale(pct) => {
                self.apply_render_scale(pct, compositor, cur, &mut effects);
            }
            ShellAction::SetPaneRenderScale { index, scale } => {
                self.apply_pane_render_scale(index, scale, compositor, cur, &mut effects);
            }
            ShellAction::SetPaneFpsCap { index, cap } => {
                self.apply_pane_fps_cap(index, cap, instances, compositor, cur, &mut effects);
            }
            ShellAction::SetVramBudget(on) => {
                self.apply_vram_budget(on, prefs, cur, &mut effects);
            }
            ShellAction::SetCpuBalance(on) => {
                self.apply_cpu_balance(on, instances, prefs, cur, &mut effects);
            }
            ShellAction::SetPriorityBoost(on) => {
                self.apply_priority_boost(on, instances, cur, &mut effects);
            }
            ShellAction::SetPerfHudMode(mode) => {
                self.apply_perf_hud_mode(mode, prefs, cur, &mut effects);
            }
            ShellAction::SetPerfHudGraph(on) => {
                prefs.edit_if(|p| {
                    if p.ui.perf_hud_graph == on {
                        false
                    } else {
                        p.ui.perf_hud_graph = on;
                        true
                    }
                });
                prefs.save();
                self.platform_hud.invalidate_hud();
            }
            ShellAction::ApplyPerfPreset(preset) => {
                self.apply_perf_preset(preset, &mut effects);
            }
            ShellAction::ApplyPerfFix(fix) => {
                self.apply_perf_fix(fix, &mut effects);
            }
            ShellAction::SavePerfDefaults => {
                self.save_perf_defaults(compositor.as_deref(), prefs, cur, &mut effects);
            }
            _ => {}
        }
        effects
    }

    fn apply_fps_cap(
        &mut self,
        cap: u16,
        instances: &[InstanceConn],
        mut compositor: Option<&mut CompositorWindow>,
        cur: &InstanceConn,
        effects: &mut PerfActionEffects,
    ) {
        self.clear_auto_fps_cap("manual FPS cap");
        self.pane_fps_caps.set(Vec::new());
        self.fps_cap.set(if cap == 0 {
            peerparty_rt::launch_types::FpsCap::Display
        } else {
            peerparty_rt::launch_types::FpsCap::Fixed(cap.clamp(15, 240))
        });
        let interval = if *self.sync_frames {
            self.fps_cap.sync_divisor()
        } else {
            0
        };
        if let Some(c) = compositor.as_deref_mut() {
            c.set_sync_interval(interval);
        }
        self.sync_all_fps_caps(instances, compositor.as_deref());
        let label = if cap == 0 {
            "Auto".to_string()
        } else {
            format!("{cap} FPS")
        };
        cur.send(&HostMsg::Note {
            text: format!("session: FPS cap updated to {label}"),
        });
        effects.toast_other_monitors = Some(("FPS cap updated".into(), label));
    }

    fn apply_render_scale(
        &self,
        pct: u8,
        compositor: Option<&mut CompositorWindow>,
        cur: &InstanceConn,
        effects: &mut PerfActionEffects,
    ) {
        if let Some(c) = compositor {
            let up = c.upscale();
            c.clear_pane_render_scales();
            c.set_quality(pct, up);
        }
        effects.panes_stale = true;
        let lbl = if pct == peerparty_protocol::session::RENDER_SCALE_AUTO {
            "Auto".to_string()
        } else {
            format!("{pct}%")
        };
        cur.send(&HostMsg::Note {
            text: format!("session: resolution scale set to {lbl} for all players"),
        });
        effects.toast_other_monitors = Some(("Resolution scale updated".into(), lbl));
    }

    fn apply_pane_render_scale(
        &self,
        index: usize,
        scale: Option<u8>,
        mut compositor: Option<&mut CompositorWindow>,
        cur: &InstanceConn,
        effects: &mut PerfActionEffects,
    ) {
        if let Some(c) = compositor.as_deref_mut() {
            c.set_pane_render_scale(index, scale);
        }
        effects.panes_stale = true;
        let lbl = match scale {
            Some(p) => format!("{p}%"),
            None => format!(
                "Auto ({}%)",
                compositor
                    .as_deref()
                    .map_or(100, |c| c.pane_render_scale(index))
            ),
        };
        cur.send(&HostMsg::Note {
            text: format!("session: P{} resolution scale set to {lbl}", index + 1),
        });
        effects.shell_toast = Some((
            peerparty_rt::t!("perf.toast_pane_scale", n = index + 1, scale = lbl),
            peerparty_ui_kit::theme::ACCENT_HI,
        ));
    }

    fn apply_pane_fps_cap(
        &mut self,
        index: usize,
        cap: Option<u16>,
        instances: &[InstanceConn],
        compositor: Option<&mut CompositorWindow>,
        cur: &InstanceConn,
        effects: &mut PerfActionEffects,
    ) {
        self.clear_auto_fps_cap("per-player FPS cap");
        let clamped = cap.filter(|&c| c > 0).map(|c| c.clamp(15, 240));
        self.pane_fps_caps.edit_if(|caps| {
            if caps.len() <= index {
                caps.resize(index + 1, None);
            }
            if let Some(slot) = caps.get_mut(index)
                && *slot != clamped
            {
                *slot = clamped;
                true
            } else {
                false
            }
        });
        self.sync_all_fps_caps(instances, compositor.as_deref());
        let lbl = match self.pane_fps_caps.get(index).copied().flatten() {
            Some(fps) => format!("{fps} FPS"),
            None => "Auto".to_string(),
        };
        cur.send(&HostMsg::Note {
            text: format!("session: P{} FPS cap set to {lbl}", index + 1),
        });
        effects.shell_toast = Some((
            peerparty_rt::t!("perf.toast_pane_fps", n = index + 1, cap = lbl),
            peerparty_ui_kit::theme::ACCENT_HI,
        ));
    }

    fn apply_vram_budget(
        &mut self,
        on: bool,
        prefs: &PrefsState,
        cur: &InstanceConn,
        effects: &mut PerfActionEffects,
    ) {
        self.vram_budget_saved.set(on);
        let key = prefs.key.clone();
        peerparty_rt::store::Settings::update(|s| {
            s.games.entry(key).or_default().split.split_no_vram_budget = !on;
        });
        cur.send(&HostMsg::Note {
            text: format!(
                "session: Share GPU memory budget saved as {} (takes effect on next session restart)",
                if on { "on" } else { "off" }
            ),
        });
        effects.shell_toast = Some((
            peerparty_rt::t!("perf.toast_vram_saved").to_string(),
            peerparty_ui_kit::theme::WARN,
        ));
    }

    fn apply_cpu_balance(
        &mut self,
        on: bool,
        instances: &[InstanceConn],
        prefs: &PrefsState,
        cur: &InstanceConn,
        effects: &mut PerfActionEffects,
    ) {
        self.cpu_balance_live.set(on);
        let key = prefs.key.clone();
        peerparty_rt::store::Settings::update(|s| {
            s.games.entry(key).or_default().split.split_no_cpu_balance = !on;
        });
        let count = perf::apply_cpu_balance_live(instances, on);
        cur.send(&HostMsg::Note {
            text: format!(
                "session: Balance CPU cores {} (applied core affinity live to {count} copies; worker thread cap applies on restart)",
                if on { "enabled" } else { "disabled" }
            ),
        });
        let msg = if on {
            peerparty_rt::t!("perf.toast_cpu_on")
        } else {
            peerparty_rt::t!("perf.toast_cpu_off")
        };
        effects.shell_toast = Some((msg.to_string(), peerparty_ui_kit::theme::GOOD));
    }

    fn apply_priority_boost(
        &mut self,
        on: bool,
        instances: &[InstanceConn],
        cur: &InstanceConn,
        effects: &mut PerfActionEffects,
    ) {
        self.priority_boost.set(on);
        let count = perf::apply_priority_boost_live(instances, on);
        cur.send(&HostMsg::Note {
            text: format!(
                "session: game process priority boost {} ({count} copies updated live)",
                if on { "enabled" } else { "restored to normal" }
            ),
        });
        let msg = if on {
            peerparty_rt::t!("perf.toast_priority_on")
        } else {
            peerparty_rt::t!("perf.toast_priority_off")
        };
        effects.shell_toast = Some((msg.to_string(), peerparty_ui_kit::theme::GOOD));
    }

    fn apply_perf_hud_mode(
        &mut self,
        mode: perf::PerfHudMode,
        prefs: &mut PrefsState,
        cur: &InstanceConn,
        effects: &mut PerfActionEffects,
    ) {
        prefs.edit_if(|p| {
            let next = mode.as_pref();
            if p.perf_hud == next {
                false
            } else {
                p.perf_hud = next.into();
                true
            }
        });
        prefs.save();
        self.platform_hud.invalidate_hud();
        cur.send(&HostMsg::Note {
            text: format!("session: in-game performance HUD set to {}", mode.as_pref()),
        });
        effects.shell_toast = Some((
            peerparty_rt::t!("perf.toast_hud_mode", mode = mode.label()),
            peerparty_ui_kit::theme::ACCENT_HI,
        ));
    }

    fn apply_perf_preset(&mut self, preset: perf::PerfPreset, effects: &mut PerfActionEffects) {
        use perf::PerfPreset;
        use shell_ui::ShellAction;
        match preset {
            PerfPreset::Native => {
                effects
                    .follow_up
                    .push(ShellAction::SetSync(StudioSync::Full));
                effects.follow_up.push(ShellAction::SetFpsCap(0));
                effects.follow_up.push(ShellAction::SetRenderScale(100));
                effects.follow_up.push(ShellAction::SetUpscale(true));
            }
            PerfPreset::Balanced => {
                effects
                    .follow_up
                    .push(ShellAction::SetSync(StudioSync::Full));
                effects.follow_up.push(ShellAction::SetFpsCap(0));
                effects.follow_up.push(ShellAction::SetRenderScale(85));
                effects.follow_up.push(ShellAction::SetUpscale(true));
            }
            PerfPreset::Performance => {
                effects
                    .follow_up
                    .push(ShellAction::SetSync(StudioSync::Full));
                effects.follow_up.push(ShellAction::SetFpsCap(60));
                effects.follow_up.push(ShellAction::SetRenderScale(75));
                effects.follow_up.push(ShellAction::SetUpscale(true));
                if !*self.priority_boost {
                    effects.follow_up.push(ShellAction::SetPriorityBoost(true));
                }
            }
            PerfPreset::Quiet => {
                effects
                    .follow_up
                    .push(ShellAction::SetSync(StudioSync::Half));
                effects.follow_up.push(ShellAction::SetRenderScale(65));
                effects.follow_up.push(ShellAction::SetUpscale(true));
            }
        }
        self.pane_fps_caps.set(Vec::new());
        effects.shell_toast = Some((
            peerparty_rt::t!("perf.toast_preset", preset = preset.label()),
            peerparty_ui_kit::theme::GOOD,
        ));
    }

    fn apply_perf_fix(&mut self, fix: perf::PerfFix, effects: &mut PerfActionEffects) {
        use perf::PerfFix;
        use shell_ui::ShellAction;
        effects.follow_up = match fix {
            PerfFix::LockSharedFps(fps) => {
                self.pane_fps_caps.set(Vec::new());
                vec![ShellAction::SetFpsCap(fps)]
            }
            PerfFix::SetRenderScale(pct) => vec![
                ShellAction::SetRenderScale(pct),
                ShellAction::SetUpscale(true),
            ],
            PerfFix::SetHalfRefresh => {
                self.pane_fps_caps.set(Vec::new());
                vec![ShellAction::SetSync(StudioSync::Half)]
            }
            PerfFix::EnableVramBudget => vec![ShellAction::SetVramBudget(true)],
            PerfFix::EnableCpuBalance => vec![ShellAction::SetCpuBalance(true)],
            PerfFix::EnablePriorityBoost => vec![ShellAction::SetPriorityBoost(true)],
        };
    }

    fn save_perf_defaults(
        &self,
        compositor: Option<&CompositorWindow>,
        prefs: &PrefsState,
        cur: &InstanceConn,
        effects: &mut PerfActionEffects,
    ) {
        let key = prefs.key.clone();
        let sync_on = *self.sync_frames;
        let fps = *self.fps_cap;
        let scale = compositor.map_or(100, CompositorWindow::render_scale);
        let upscale = compositor.is_none_or(CompositorWindow::upscale);
        let vram_on = *self.vram_budget_saved;
        let cpu_on = *self.cpu_balance_live;
        peerparty_rt::store::Settings::update(|s| {
            let g = s.games.entry(key).or_default();
            g.split.split_no_sync = !sync_on;
            g.split_fps = fps;
            g.split_render_scale = scale;
            g.split.split_no_upscale = !upscale;
            g.split.split_no_vram_budget = !vram_on;
            g.split.split_no_cpu_balance = !cpu_on;
        });
        let scale_lbl = if scale == peerparty_protocol::session::RENDER_SCALE_AUTO {
            "Auto".to_string()
        } else {
            format!("{scale}%")
        };
        cur.send(&HostMsg::Note {
            text: format!("session: saved performance settings as game defaults (scale={scale_lbl}, upscale={upscale}, sync={sync_on})"),
        });
        effects.shell_toast = Some((
            peerparty_rt::t!("perf.toast_saved_defaults").to_string(),
            peerparty_ui_kit::theme::GOOD,
        ));
    }
}

pub(super) fn apply_shell_actions(host: &mut SessionHost, actions: Vec<shell_ui::ShellAction>) {
    use shell_ui::ShellAction;
    for act in actions {
        match act {
            ShellAction::Studio(sa) => apply_studio_action(host, sa),
            ShellAction::Resume => {
                host.input.hub.stop_rumble();
            }
            ShellAction::CloseSession => {
                host.input.hub.stop_rumble();
                host.shell.ui.cancel_auto_zoom();
                host.lifecycle.pending_switch_args = None;
                crate::session_handoff::clear_pending_switch_game();
                if let Some(c) = host.compositor.as_ref() {
                    match *host.lifecycle.close {
                        ClosePhase::Idle => {
                            c.close_instances(&host.instances, "Close Session in Unified Shell");
                            host.lifecycle.close.set(ClosePhase::Waiting {
                                since: Instant::now(),
                            });
                        }
                        ClosePhase::Waiting { .. } => {
                            host.lifecycle
                                .close
                                .set(ClosePhase::Escalated { at: Instant::now() });
                            c.terminate_instances(&host.instances, "Force Close in Unified Shell");
                        }
                        ClosePhase::Escalated { .. } => {}
                    }
                } else if !host.lifecycle.close.is_closing() {
                    host.lifecycle.close.set(ClosePhase::Waiting {
                        since: Instant::now(),
                    });
                }
            }
            ShellAction::SwitchGame(req) => {
                host.input.hub.stop_rumble();
                host.shell.ui.cancel_auto_zoom();
                if peerparty_rt::shell_state::is_unified_shell_mode() {
                    peerparty_rt::shell_state::set_pending_split_switch(req.split_players >= 2);
                    crate::session_handoff::set_pending_switch_game(req);
                } else {
                    host.lifecycle.pending_switch_args = Some(req.args);
                }
                if let Some(c) = host.compositor.as_ref() {
                    c.close_instances(&host.instances, "Switch Game from Unified Shell Library");
                }
                if !host.lifecycle.close.is_closing() {
                    host.lifecycle.close.set(ClosePhase::Waiting {
                        since: Instant::now(),
                    });
                }
            }
            ShellAction::SyncPrefs(before, after) => {
                host.prefs.apply_sync(before, after, &host.instances);
                host.overlay
                    .refresh_hints(&host.prefs, *host.focus, host.compositor.is_some());
            }
            ShellAction::ToggleMute(i) => apply_studio_action(host, StudioAction::ToggleMute(i)),
            #[cfg(unix)]
            ShellAction::SetAudioPerDisplay(on) => platform::set_audio_per_display(host, on),
            #[cfg(unix)]
            ShellAction::CyclePlayerAudioSink(i) => platform::cycle_player_audio_sink(host, i),
            ShellAction::ToggleZoom(i) => apply_studio_action(host, StudioAction::ToggleZoom(i)),
            ShellAction::AcceptInvite(ci, id) => {
                let is_code = host
                    .instances
                    .get(ci)
                    .and_then(|inst| inst.state.pending.iter().find(|p| p.id == id))
                    .is_some_and(|p| !p.code.is_empty());
                if is_code && host.shell.ui.is_visible() {
                    host.shell
                        .pending_after_close
                        .push((ci, HostMsg::Accept { id }));
                } else if let Some(inst) = host.instances.get(ci) {
                    inst.send(&HostMsg::Accept { id });
                }
            }
            ShellAction::DeclineInvite(ci, id) => {
                if let Some(inst) = host.instances.get(ci) {
                    inst.send(&HostMsg::Decline { id });
                }
            }
            ShellAction::InviteAll(ci) => {
                if let Some(inst) = host.instances.get(ci) {
                    inst.send(&HostMsg::Invite { to: None });
                }
            }
            ShellAction::InvitePeer { from_copy, peer_id } => {
                if let Some(inst) = host.instances.get(from_copy) {
                    inst.send(&HostMsg::Invite { to: Some(peer_id) });
                }
            }
            ShellAction::JoinPeer { copy_idx, peer_id } => {
                if let Some(inst) = host.instances.get(copy_idx) {
                    inst.send(&HostMsg::Join { peer: peer_id });
                }
            }
            ShellAction::PasteCode(ci) => {
                if host.shell.ui.is_visible() {
                    host.shell.pending_after_close.push((ci, HostMsg::Paste));
                } else if let Some(inst) = host.instances.get(ci) {
                    inst.send(&HostMsg::Paste);
                }
            }
            ShellAction::TogglePeerMute {
                copy_idx,
                peer_id,
                on,
            } => {
                if let Some(inst) = host.instances.get_mut(copy_idx) {
                    inst.state.edit_if(|st| {
                        if let Some(p) = st.peers.iter_mut().find(|p| p.id == peer_id)
                            && p.muted != on
                        {
                            p.muted = on;
                            true
                        } else {
                            false
                        }
                    });
                    inst.send(&HostMsg::Mute { peer: peer_id, on });
                }
            }
            ShellAction::BlockPeer { copy_idx, peer_id } => {
                if let Some(inst) = host.instances.get(copy_idx) {
                    inst.send(&HostMsg::Block { peer: peer_id });
                }
            }
            ShellAction::UnblockPeer { copy_idx, peer_id } => {
                if let Some(inst) = host.instances.get(copy_idx) {
                    inst.send(&HostMsg::Unblock { peer: peer_id });
                }
            }
            ShellAction::FixFirewall(public) => {
                if !host.firewall.watcher.fixing() {
                    if desktop::exclusive_fullscreen() {
                        host.shell.ui.show_toast(
                            peerparty_rt::t!("toast.fullscreen_fix"),
                            peerparty_ui_kit::theme::WARN,
                        );
                    } else {
                        session_shell::finish_shell_close(host, "Fix Firewall");
                        host.firewall.watcher.fix(public);
                    }
                }
            }
            ShellAction::ToggleKbmOff
            | ShellAction::AssignInputDevice { .. }
            | ShellAction::UnassignInputDevice { .. }
            | ShellAction::SetLiveProfile { .. }
            | ShellAction::ApplyLivePreset(_) => {
                let focus_idx = *host.focus;
                let Some(cur) = host.instances.get(focus_idx) else {
                    continue;
                };
                let outcome = host.input.routing.apply_shell_action(
                    act,
                    *host.lifecycle.stagger.total_count,
                    &host.instances,
                    cur,
                    &mut host.input.hub,
                    &mut host.input.pads,
                );
                if outcome.sync_direct {
                    host.sync_direct_routing(true);
                }
                if outcome.update_capture {
                    host.update_capture();
                }
                if let Some((title, detail)) = outcome.toast_other_monitors {
                    host.overlay.toast_other_monitors(
                        &host.prefs,
                        host.shell.monitor,
                        &host.instances,
                        host.compositor.as_ref(),
                        title,
                        detail,
                    );
                }
            }
            ShellAction::SetSync(_)
            | ShellAction::SetFpsCap(_)
            | ShellAction::SetUpscale(_)
            | ShellAction::SetRenderScale(_)
            | ShellAction::SetPaneRenderScale { .. }
            | ShellAction::SetPaneFpsCap { .. }
            | ShellAction::SetVramBudget(_)
            | ShellAction::SetCpuBalance(_)
            | ShellAction::SetPriorityBoost(_)
            | ShellAction::SetPerfHudMode(_)
            | ShellAction::SetPerfHudGraph(_)
            | ShellAction::ApplyPerfPreset(_)
            | ShellAction::ApplyPerfFix(_)
            | ShellAction::SavePerfDefaults => apply_perf_shell_action(host, act),
            ShellAction::CopyRoomCode(code) => host.send_cur(&HostMsg::Copy { text: code }),
            ShellAction::SwitchStageMonitor(m) => {
                let host_mon = host.shell.monitor.unwrap_or(0);
                if let Some(c) = host.compositor.as_mut() {
                    c.set_stage_monitor_on(host_mon, (m != host_mon).then_some(m), &host.instances);
                }
            }
            ShellAction::ToggleCompanion(_)
            | ShellAction::SetCompanionHttps(_)
            | ShellAction::SetCompanionQuality(_)
            | ShellAction::SetCompanionInputEnabled(_)
            | ShellAction::DisconnectCompanion
            | ShellAction::MovePaneToCompanion(_)
            | ShellAction::MovePaneFromCompanion(_)
            | ShellAction::CopyCompanionUrl(_) => {
                session_companion::apply_shell_action(host, act);
            }
            ShellAction::Haptic(h) => {
                host.input.hub.rumble(h);
                host.companion.push_ui_haptic(h);
            }
        }
    }
}

/// When a Layout Studio `Commit` or `Save` moves a pane onto the single-stream Companion
/// Screen (`cm`) while another pane was already there, swaps the previous Companion pane(s)
/// onto the newly moved pane's old monitor so moving any pane (including higher indices)
/// succeeds cleanly instead of being evicted back by `enforce_single_companion_pane`.
fn resolve_companion_commit_slots(
    old_slots: &[PaneSlot],
    slots: &mut [PaneSlot],
    cm: usize,
    mon_count: usize,
) {
    if mon_count < 2 || cm >= mon_count {
        return;
    }
    let newly_on_cm = (0..slots.len()).find(|&i| {
        slots
            .get(i)
            .is_some_and(|s| usize::from(s.monitor).min(mon_count - 1) == cm)
            && old_slots
                .get(i)
                .is_some_and(|o| usize::from(o.monitor).min(mon_count - 1) != cm)
    });
    let Some(moved) = newly_on_cm else {
        return;
    };
    let old_mon = old_slots
        .get(moved)
        .map_or(0, |o| usize::from(o.monitor).min(mon_count - 1));
    let evict_dest = if old_mon != cm { old_mon } else { 0 };
    let prev_on_cm: Vec<usize> = (0..slots.len())
        .filter(|&i| {
            i != moved
                && slots
                    .get(i)
                    .is_some_and(|s| usize::from(s.monitor).min(mon_count - 1) == cm)
        })
        .collect();
    for other in prev_on_cm {
        peerparty_layout::move_pane_to_monitor(slots, other, evict_dest, mon_count);
    }
}

/// Syncs post-enforcement compositor slots back into Layout Studio UI state whenever the
/// compositor adjusted them (e.g. Companion single-pane enforcement on `Commit`/`Preset`).
fn sync_studio_slots_from_compositor(host: &mut SessionHost) {
    let Some(c) = host.compositor.as_ref() else {
        return;
    };
    let slots = c.slots();
    let mon_count = c.monitors().len();
    let ui_diff = host.shell.ui.studio.slots != slots;
    let overlay_diff = host.shell.studio.active && host.shell.studio.slots != slots;
    if !ui_diff && !overlay_diff {
        return;
    }
    let synced = slots.to_vec();
    if ui_diff && overlay_diff {
        host.shell.ui.studio.set_slots(synced.clone());
        host.shell.ui.studio.sync_selected_to_monitor(mon_count);
        host.shell.ui.mark_dirty();
        host.shell.studio.set_slots(synced);
        host.shell.studio.sync_selected_to_monitor(mon_count);
    } else if ui_diff {
        host.shell.ui.studio.set_slots(synced);
        host.shell.ui.studio.sync_selected_to_monitor(mon_count);
        host.shell.ui.mark_dirty();
    } else {
        host.shell.studio.set_slots(synced);
        host.shell.studio.sync_selected_to_monitor(mon_count);
    }
}

pub(super) fn apply_studio_action(host: &mut SessionHost, action: StudioAction) {
    match action {
        StudioAction::Preview(slots) => {
            if let Some(c) = host.compositor.as_mut() {
                c.preview_slots(slots, &host.instances);
            }
        }
        StudioAction::Commit(mut slots) => {
            let host_mon = host.shell.monitor.unwrap_or(0);
            let mut affected = Vec::new();
            if let Some(c) = host.compositor.as_mut() {
                let old_slots = c.slots().to_vec();
                let mon_count = c.monitors().len();
                if let Some(cm) = c.companion_monitor() {
                    resolve_companion_commit_slots(&old_slots, &mut slots, cm, mon_count);
                }
                c.set_zoomed(false);
                c.set_layout(LayoutPreset::Slots(slots));
                let final_slots = c.slots();
                if mon_count > 1 {
                    for (i, inst) in host
                        .instances
                        .iter()
                        .take(host.overlay.panes.len())
                        .enumerate()
                    {
                        if inst.is_gone() {
                            continue;
                        }
                        let old_s = old_slots.get(i).copied();
                        let new_s = final_slots.get(i).copied();
                        if old_s != new_s
                            && (old_s.is_some_and(|s| s.monitor as usize != host_mon)
                                || new_s.is_some_and(|s| s.monitor as usize != host_mon))
                        {
                            affected.push(i);
                        }
                    }
                }
            }
            sync_studio_slots_from_compositor(host);
            host.reconcile_pane_overlay_monitors();
            host.update_capture();
            if host.prefs.ui.toasts {
                for i in affected {
                    if let Some(pane) = host.overlay.panes.get_mut(i) {
                        pane.overlay
                            .toast("Layout updated", "Pane arrangement changed");
                    }
                }
            }
            host.sync_audio_monitors();
            host.lifecycle.panes_stale = true;
        }
        StudioAction::Preset(preset) => {
            if let Some(c) = host.compositor.as_mut() {
                c.set_zoomed(false);
                c.set_layout(preset);
            }
            sync_studio_slots_from_compositor(host);
            host.reconcile_pane_overlay_monitors();
            host.update_capture();
            host.sync_audio_monitors();
            host.lifecycle.panes_stale = true;
        }
        StudioAction::ToggleMute(i) => apply_studio_toggle_mute(host, i),
        StudioAction::ToggleZoom(i) => {
            if host.instances.get(i).is_some_and(|inst| !inst.is_gone()) {
                host.set_focus(i);
                if let Some(c) = host.compositor.as_mut() {
                    let same = c.zoomed() && c.focused() == i;
                    c.focus_pane(i);
                    c.set_zoomed(!same);
                }
                host.lifecycle.panes_stale = true;
                session_shell::close_layout_studio(host);
            }
        }
        StudioAction::SetSync(mode) => apply_studio_sync(host, mode),
        StudioAction::Save(mut slots) => {
            let saved_slots = if let Some(c) = host.compositor.as_mut() {
                let old_slots = c.slots().to_vec();
                let mon_count = c.monitors().len();
                if let Some(cm) = c.companion_monitor() {
                    resolve_companion_commit_slots(&old_slots, &mut slots, cm, mon_count);
                }
                c.set_zoomed(false);
                c.set_layout(LayoutPreset::Slots(slots));
                c.slots().to_vec()
            } else {
                slots
            };
            host.reconcile_pane_overlay_monitors();
            host.update_capture();
            if let Some(cur) = host.cur() {
                session_shell::save_custom_layout(
                    &saved_slots,
                    &host.prefs.key,
                    host.compositor.as_ref(),
                    cur,
                );
            }
            host.sync_audio_monitors();
            host.lifecycle.panes_stale = true;
        }
        StudioAction::Close => session_shell::close_layout_studio(host),
    }
}

fn apply_perf_shell_action(host: &mut SessionHost, act: shell_ui::ShellAction) {
    let focus_idx = *host.focus;
    let Some(cur) = host.instances.get(focus_idx) else {
        return;
    };
    let effects = host.perf.apply_shell_action(
        act,
        &host.instances,
        host.compositor.as_mut(),
        &mut host.prefs,
        cur,
    );
    if effects.panes_stale {
        host.lifecycle.panes_stale = true;
    }
    if effects.studio_dirty {
        host.shell.studio.dirty = true;
    }
    if !effects.follow_up.is_empty() {
        apply_shell_actions(host, effects.follow_up);
    }
    if let Some((title, detail)) = effects.toast_other_monitors {
        host.overlay.toast_other_monitors(
            &host.prefs,
            host.shell.monitor,
            &host.instances,
            host.compositor.as_ref(),
            title,
            detail,
        );
    }
    if let Some((msg, color)) = effects.shell_toast {
        host.shell.ui.show_toast(msg, color);
    }
}

fn apply_studio_toggle_mute(host: &mut SessionHost, i: usize) {
    if let Some(inst) = host.instances.get(i) {
        let muted = host.audio.get_mut().toggle_slot(i, inst.pid);
        let msg = if muted {
            format!("session: muted player {}'s game audio", i + 1)
        } else {
            format!("session: unmuted player {}'s game audio", i + 1)
        };
        inst.send(&HostMsg::Note { text: msg });
        host.shell.studio.dirty = true;
    }
}

fn apply_studio_sync(host: &mut SessionHost, mode: StudioSync) {
    if let Some(cur) = host.instances.get(*host.focus) {
        let short = host
            .perf
            .apply_sync_mode(mode, &host.instances, host.compositor.as_mut(), cur);
        host.overlay.toast_other_monitors(
            &host.prefs,
            host.shell.monitor,
            &host.instances,
            host.compositor.as_ref(),
            "VSync updated",
            short,
        );
    }
    host.shell.studio.dirty = true;
}
