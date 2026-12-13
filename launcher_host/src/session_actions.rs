use std::time::Instant;

use peerparty_protocol::ipc::HostMsg;

use super::*;

impl SessionHost {
    /// Pushes a brief non-blocking corner toast to every running pane on monitors other than
    /// `shell_monitor` (rendered by `frame_toasts()` via `c.set_pane_toast(i, ...)` in Layer 1).
    fn toast_other_monitors(&mut self, title: impl Into<String>, detail: impl Into<String>) {
        if !self.prefs.toasts {
            return;
        }
        let Some(c) = self.compositor.as_ref() else {
            return;
        };
        if c.monitors().len() <= 1 {
            return;
        }
        let host_mon = self.shell.monitor.unwrap_or(0);
        let (title, detail) = (title.into(), detail.into());
        for i in 0..self.overlay.panes.len() {
            if !self.instances[i].is_gone() && c.pane_monitor(i) != host_mon {
                self.overlay.panes[i]
                    .overlay
                    .toast(title.clone(), detail.clone());
            }
        }
    }

    pub(super) fn apply_shell_actions(&mut self, actions: Vec<shell_ui::ShellAction>) {
        use shell_ui::ShellAction;
        for act in actions {
            match act {
                ShellAction::Studio(sa) => self.apply_studio_action(sa),
                ShellAction::Resume => {
                    self.input.stop_rumble();
                }
                ShellAction::CloseSession => {
                    self.input.stop_rumble();
                    self.shell.ui.cancel_auto_zoom();
                    if let Some(c) = self.compositor.as_ref() {
                        match *self.close {
                            ClosePhase::Idle => {
                                c.close_instances(
                                    &self.instances,
                                    "Close Session in Unified Shell",
                                );
                                self.close.set(ClosePhase::Waiting {
                                    since: Instant::now(),
                                });
                            }
                            ClosePhase::Waiting { .. } => {
                                self.close.set(ClosePhase::Escalated { at: Instant::now() });
                                c.terminate_instances(
                                    &self.instances,
                                    "Force Close in Unified Shell",
                                );
                            }
                            ClosePhase::Escalated { .. } => {}
                        }
                    } else if !self.close.is_closing() {
                        self.close.set(ClosePhase::Waiting {
                            since: Instant::now(),
                        });
                    }
                }
                ShellAction::SwitchGame(req) => {
                    self.input.stop_rumble();
                    self.shell.ui.cancel_auto_zoom();
                    if peerparty_launcher_rt::shell_state::is_unified_shell_mode() {
                        peerparty_launcher_rt::shell_state::set_pending_split_switch(
                            req.split_players >= 2,
                        );
                        *PENDING_SWITCH_GAME.lock() = Some(req);
                    } else if let Ok(exe) = std::env::current_exe() {
                        let _ = std::process::Command::new(exe).args(&req.args).spawn();
                    }
                    if let Some(c) = self.compositor.as_ref() {
                        c.close_instances(
                            &self.instances,
                            "Switch Game from Unified Shell Library",
                        );
                    }
                    if !self.close.is_closing() {
                        self.close.set(ClosePhase::Waiting {
                            since: Instant::now(),
                        });
                    }
                }
                ShellAction::SyncPrefs(before, after) => self.apply_sync_prefs(before, after),
                ShellAction::ToggleMute(i) => self.apply_studio_action(StudioAction::ToggleMute(i)),
                #[cfg(unix)]
                ShellAction::SetAudioPerDisplay(on) => platform::set_audio_per_display(self, on),
                #[cfg(unix)]
                ShellAction::CyclePlayerAudioSink(i) => platform::cycle_player_audio_sink(self, i),
                ShellAction::ToggleZoom(i) => self.apply_studio_action(StudioAction::ToggleZoom(i)),
                ShellAction::AcceptInvite(ci, id) => {
                    let is_code = self
                        .instances
                        .get(ci)
                        .and_then(|inst| inst.state.pending.iter().find(|p| p.id == id))
                        .is_some_and(|p| !p.code.is_empty());
                    if is_code && self.shell.ui.is_visible() {
                        self.shell
                            .pending_after_close
                            .push((ci, HostMsg::Accept { id }));
                    } else if let Some(inst) = self.instances.get(ci) {
                        inst.send(&HostMsg::Accept { id });
                    }
                }
                ShellAction::DeclineInvite(ci, id) => {
                    if let Some(inst) = self.instances.get(ci) {
                        inst.send(&HostMsg::Decline { id });
                    }
                }
                ShellAction::InviteAll(ci) => {
                    if let Some(inst) = self.instances.get(ci) {
                        inst.send(&HostMsg::Invite { to: None });
                    }
                }
                ShellAction::InvitePeer { from_copy, peer_id } => {
                    if let Some(inst) = self.instances.get(from_copy) {
                        inst.send(&HostMsg::Invite { to: Some(peer_id) });
                    }
                }
                ShellAction::JoinPeer { copy_idx, peer_id } => {
                    if let Some(inst) = self.instances.get(copy_idx) {
                        inst.send(&HostMsg::Join { peer: peer_id });
                    }
                }
                ShellAction::PasteCode(ci) => {
                    if self.shell.ui.is_visible() {
                        self.shell.pending_after_close.push((ci, HostMsg::Paste));
                    } else if let Some(inst) = self.instances.get(ci) {
                        inst.send(&HostMsg::Paste);
                    }
                }
                ShellAction::TogglePeerMute {
                    copy_idx,
                    peer_id,
                    on,
                } => {
                    if let Some(inst) = self.instances.get_mut(copy_idx) {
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
                    if let Some(inst) = self.instances.get(copy_idx) {
                        inst.send(&HostMsg::Block { peer: peer_id });
                    }
                }
                ShellAction::UnblockPeer { copy_idx, peer_id } => {
                    if let Some(inst) = self.instances.get(copy_idx) {
                        inst.send(&HostMsg::Unblock { peer: peer_id });
                    }
                }
                ShellAction::FixFirewall(public) => {
                    if !self.firewall.watcher.fixing() {
                        if desktop::exclusive_fullscreen() {
                            self.shell.ui.show_toast(
                                peerparty_launcher_rt::t!("toast.fullscreen_fix"),
                                peerparty_launcher_ui_kit::theme::WARN,
                            );
                        } else {
                            self.finish_shell_close("Fix Firewall");
                            self.firewall.watcher.fix(public);
                        }
                    }
                }
                ShellAction::ToggleKbmOff
                | ShellAction::AssignInputDevice { .. }
                | ShellAction::UnassignInputDevice { .. }
                | ShellAction::SetLiveProfile { .. }
                | ShellAction::ApplyLivePreset(_) => self.apply_input_shell_action(act),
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
                | ShellAction::SavePerfDefaults => self.apply_perf_shell_action(act),
                ShellAction::CopyRoomCode(code) => {
                    self.cur().send(&HostMsg::Copy { text: code });
                }
                ShellAction::SwitchStageMonitor(m) => {
                    let host_mon = self.shell.monitor.unwrap_or(0);
                    if let Some(c) = self.compositor.as_mut() {
                        c.set_stage_monitor_on(
                            host_mon,
                            (m != host_mon).then_some(m),
                            &self.instances,
                        );
                    }
                }
                ShellAction::Haptic(h) => {
                    self.input.rumble(h);
                }
            }
        }
    }

    fn apply_sync_prefs(&mut self, before: Prefs, after: Prefs) {
        // Diff only the fields edited in the embedded UI so per-game or CLI `--set`
        // overrides active for this session are never clobbered.
        self.prefs.edit_if(|prefs| {
            let mut changed = false;
            macro_rules! sync_field {
                ($f:ident) => {
                    if after.$f != before.$f && prefs.$f != after.$f {
                        prefs.$f = after.$f.clone();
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
            sync_field!(effects);
            sync_field!(language);
            sync_field!(overlay);
            sync_field!(overlay_scale);
            sync_field!(glyphs);
            sync_field!(hotkeys);
            sync_field!(toasts);
            sync_field!(perf_hud);
            sync_field!(perf_hud_graph);
            changed
        });

        self.prefs.mark_file_synced(after.clone());

        if after.effects != before.effects {
            peerparty_launcher_ui_kit::theme::set_effects(self.prefs.effects);
        }
        if after.language != before.language {
            peerparty_launcher_rt::i18n::set(&self.prefs.language);
        }
        if after.room != before.room {
            let val = self.prefs.room.clone();
            for inst in self.instances.iter().filter(|c| !c.is_gone()) {
                inst.send(&HostMsg::Set {
                    key: "room".into(),
                    value: val.clone(),
                });
            }
        }
        if after.public != before.public {
            let val = if self.prefs.public { "1" } else { "0" };
            for inst in self.instances.iter().filter(|c| !c.is_gone()) {
                inst.send(&HostMsg::Set {
                    key: "public".into(),
                    value: val.into(),
                });
            }
        }
        if after.internet != before.internet {
            let val = if self.prefs.internet { "1" } else { "0" };
            for inst in self.instances.iter().filter(|c| !c.is_gone()) {
                inst.send(&HostMsg::Set {
                    key: "internet".into(),
                    value: val.into(),
                });
            }
        }
        if after.auto_accept != before.auto_accept {
            let val = if self.prefs.auto_accept {
                "auto"
            } else {
                "ask"
            };
            for inst in self.instances.iter().filter(|c| !c.is_gone()) {
                inst.send(&HostMsg::Set {
                    key: "auto_accept".into(),
                    value: val.into(),
                });
            }
        }
        if after.name != before.name && !self.prefs.name.trim().is_empty() {
            let val = self.prefs.name.clone();
            if let Some(inst) = self.instances.first().filter(|c| !c.is_gone()) {
                inst.send(&HostMsg::Set {
                    key: "name".into(),
                    value: val,
                });
            }
        }
        if after.voice != before.voice {
            let val = if self.prefs.voice { "on" } else { "off" };
            for inst in self.instances.iter().filter(|c| !c.is_gone()) {
                inst.send(&HostMsg::Set {
                    key: "voice".into(),
                    value: val.into(),
                });
            }
        }
        self.refresh_hints();
    }

    fn apply_input_shell_action(&mut self, act: shell_ui::ShellAction) {
        use shell_ui::ShellAction;
        match act {
            ShellAction::ToggleKbmOff => {
                self.routing.kbm_off.set(!*self.routing.kbm_off);
                self.routing.direct_sig = 0;
                self.sync_direct_routing(true);
                self.cur().send(&HostMsg::Note {
                    text: format!(
                        "input: keyboard and mouse in games turned {}",
                        if *self.routing.kbm_off { "off" } else { "on" }
                    ),
                });
                self.toast_other_monitors(
                    if *self.routing.kbm_off {
                        "Keyboard & mouse off"
                    } else {
                        "Keyboard & mouse on"
                    },
                    "Updated from Full Menu",
                );
            }
            ShellAction::AssignInputDevice { target, device } => {
                let total = self
                    .stagger
                    .total_count
                    .max(self.instances.len())
                    .max(target + 1);
                let mut profiles: Vec<InstanceInputs> = self
                    .routing
                    .inputs
                    .iter()
                    .map(SlotInput::to_profile)
                    .collect();
                profiles.resize_with(total, InstanceInputs::auto);
                peerparty_launcher_input::stage::assign_device_to_instance(
                    &mut profiles,
                    target,
                    &device,
                );
                self.routing.inputs.set(
                    profiles
                        .into_iter()
                        .map(InstanceInputs::into_slot_input)
                        .collect(),
                );
                if matches!(
                    device,
                    peerparty_launcher_input::stage::StageDevice::Keyboard { .. }
                        | peerparty_launcher_input::stage::StageDevice::Mouse { .. }
                ) {
                    self.routing.kbm_off.set(false);
                }
                self.rebuild_seat_map();
                self.sync_direct_routing(true);
                self.update_capture();
                let (_, label) = device.name_entry();
                self.cur().send(&HostMsg::Note {
                    text: format!("input: assigned {label} to player {}", target + 1),
                });
            }
            ShellAction::UnassignInputDevice { target, device } => {
                let total = self.stagger.total_count.max(self.instances.len());
                let mut profiles: Vec<InstanceInputs> = self
                    .routing
                    .inputs
                    .iter()
                    .map(SlotInput::to_profile)
                    .collect();
                profiles.resize_with(total, InstanceInputs::auto);
                peerparty_launcher_input::stage::unassign_device_from_instance(
                    &mut profiles,
                    target,
                    &device,
                );
                self.routing.inputs.set(
                    profiles
                        .into_iter()
                        .map(InstanceInputs::into_slot_input)
                        .collect(),
                );
                self.rebuild_seat_map();
                self.sync_direct_routing(true);
                self.update_capture();
                let (_, label) = device.name_entry();
                self.cur().send(&HostMsg::Note {
                    text: format!("input: unassigned {label} from player {}", target + 1),
                });
            }
            ShellAction::SetLiveProfile { target, profile } => {
                if matches!(profile.keyboard, KbmDeviceBinding::Pinned(_))
                    || matches!(profile.mouse, KbmDeviceBinding::Pinned(_))
                {
                    self.routing.kbm_off.set(false);
                }
                self.apply_live_profile(target, profile);
                self.sync_direct_routing(true);
                self.update_capture();
            }
            ShellAction::ApplyLivePreset(preset) => {
                let total = self.stagger.total_count.max(self.instances.len());
                let mut next = preset;
                next.resize_with(total, InstanceInputs::auto);
                if next.iter().any(|p| {
                    matches!(p.keyboard, KbmDeviceBinding::Pinned(_))
                        || matches!(p.mouse, KbmDeviceBinding::Pinned(_))
                }) {
                    self.routing.kbm_off.set(false);
                }
                self.routing.inputs.set(
                    next.into_iter()
                        .map(InstanceInputs::into_slot_input)
                        .collect(),
                );
                self.rebuild_seat_map();
                self.sync_direct_routing(true);
                self.update_capture();
                self.cur().send(&HostMsg::Note {
                    text: "input: applied live input preset".into(),
                });
                self.toast_other_monitors(
                    "Input preset applied",
                    "Controller and keyboard assignments updated",
                );
            }
            _ => {}
        }
    }

    fn apply_perf_shell_action(&mut self, act: shell_ui::ShellAction) {
        use shell_ui::ShellAction;
        match act {
            ShellAction::SetSync(mode) => self.apply_studio_action(StudioAction::SetSync(mode)),
            ShellAction::SetFpsCap(cap) => {
                self.clear_auto_fps_cap("manual FPS cap");
                self.perf.pane_fps_caps.set(Vec::new());
                self.perf.fps_cap.set(if cap == 0 {
                    peerparty_launcher_rt::launch_types::FpsCap::Display
                } else {
                    peerparty_launcher_rt::launch_types::FpsCap::Fixed(cap.clamp(15, 240))
                });
                let interval = if *self.perf.sync_frames {
                    self.perf.fps_cap.sync_divisor()
                } else {
                    0
                };
                if let Some(c) = self.compositor.as_mut() {
                    c.set_sync_interval(interval);
                }
                self.sync_all_fps_caps();
                let label = if cap == 0 {
                    "Auto".to_string()
                } else {
                    format!("{cap} FPS")
                };
                self.cur().send(&HostMsg::Note {
                    text: format!("session: FPS cap updated to {label}"),
                });
                self.toast_other_monitors("FPS cap updated", label);
            }
            ShellAction::SetUpscale(on) => {
                if let Some(c) = self.compositor.as_mut() {
                    let rs = c.render_scale();
                    c.set_quality(rs, on);
                }
            }
            ShellAction::SetRenderScale(pct) => {
                if let Some(c) = self.compositor.as_mut() {
                    let up = c.upscale();
                    c.clear_pane_render_scales();
                    c.set_quality(pct, up);
                }
                self.panes_stale = true;
                let lbl = if pct == peerparty_protocol::session::RENDER_SCALE_AUTO {
                    "Auto".to_string()
                } else {
                    format!("{pct}%")
                };
                self.cur().send(&HostMsg::Note {
                    text: format!("session: resolution scale set to {lbl} for all players"),
                });
                self.toast_other_monitors("Resolution scale updated", lbl);
            }
            ShellAction::SetPaneRenderScale { index, scale } => {
                if let Some(c) = self.compositor.as_mut() {
                    c.set_pane_render_scale(index, scale);
                }
                self.panes_stale = true;
                let lbl = match scale {
                    Some(p) => format!("{p}%"),
                    None => format!(
                        "Auto ({}%)",
                        self.compositor
                            .as_ref()
                            .map_or(100, |c| c.pane_render_scale(index))
                    ),
                };
                self.cur().send(&HostMsg::Note {
                    text: format!("session: P{} resolution scale set to {lbl}", index + 1),
                });
                self.shell.ui.show_toast(
                    peerparty_launcher_rt::t!("perf.toast_pane_scale", n = index + 1, scale = lbl),
                    peerparty_launcher_ui_kit::theme::ACCENT_HI,
                );
            }
            ShellAction::SetPaneFpsCap { index, cap } => {
                self.clear_auto_fps_cap("per-player FPS cap");
                let clamped = cap.filter(|&c| c > 0).map(|c| c.clamp(15, 240));
                self.perf.pane_fps_caps.edit_if(|caps| {
                    if caps.len() <= index {
                        caps.resize(index + 1, None);
                    }
                    if caps[index] == clamped {
                        false
                    } else {
                        caps[index] = clamped;
                        true
                    }
                });
                self.sync_all_fps_caps();
                let lbl = match self.perf.pane_fps_caps[index] {
                    Some(fps) => format!("{fps} FPS"),
                    None => "Auto".to_string(),
                };
                self.cur().send(&HostMsg::Note {
                    text: format!("session: P{} FPS cap set to {lbl}", index + 1),
                });
                self.shell.ui.show_toast(
                    peerparty_launcher_rt::t!("perf.toast_pane_fps", n = index + 1, cap = lbl),
                    peerparty_launcher_ui_kit::theme::ACCENT_HI,
                );
            }
            ShellAction::SetVramBudget(on) => {
                self.perf.vram_budget_saved.set(on);
                let key = self.prefs.key.clone();
                peerparty_launcher_rt::store::Settings::update(|s| {
                    s.games.entry(key).or_default().split_no_vram_budget = !on;
                });
                self.cur().send(&HostMsg::Note {
                    text: format!(
                        "session: Share GPU memory budget saved as {} (takes effect on next session restart)",
                        if on { "on" } else { "off" }
                    ),
                });
                self.shell.ui.show_toast(
                    peerparty_launcher_rt::t!("perf.toast_vram_saved"),
                    peerparty_launcher_ui_kit::theme::WARN,
                );
            }
            ShellAction::SetCpuBalance(on) => {
                self.perf.cpu_balance_live.set(on);
                let key = self.prefs.key.clone();
                peerparty_launcher_rt::store::Settings::update(|s| {
                    s.games.entry(key).or_default().split_no_cpu_balance = !on;
                });
                let count = perf::apply_cpu_balance_live(&self.instances, on);
                self.cur().send(&HostMsg::Note {
                    text: format!(
                        "session: Balance CPU cores {} (applied core affinity live to {count} copies; worker thread cap applies on restart)",
                        if on { "enabled" } else { "disabled" }
                    ),
                });
                let msg = if on {
                    peerparty_launcher_rt::t!("perf.toast_cpu_on")
                } else {
                    peerparty_launcher_rt::t!("perf.toast_cpu_off")
                };
                self.shell
                    .ui
                    .show_toast(msg, peerparty_launcher_ui_kit::theme::GOOD);
            }
            ShellAction::SetPriorityBoost(on) => {
                self.perf.priority_boost.set(on);
                let count = perf::apply_priority_boost_live(&self.instances, on);
                self.cur().send(&HostMsg::Note {
                    text: format!(
                        "session: game process priority boost {} ({count} copies updated live)",
                        if on { "enabled" } else { "restored to normal" }
                    ),
                });
                let msg = if on {
                    peerparty_launcher_rt::t!("perf.toast_priority_on")
                } else {
                    peerparty_launcher_rt::t!("perf.toast_priority_off")
                };
                self.shell
                    .ui
                    .show_toast(msg, peerparty_launcher_ui_kit::theme::GOOD);
            }
            ShellAction::SetPerfHudMode(mode) => {
                self.prefs.edit_if(|p| {
                    let next = mode.as_pref();
                    if p.perf_hud == next {
                        false
                    } else {
                        p.perf_hud = next.into();
                        true
                    }
                });
                self.save_prefs();
                self.perf.platform_hud.invalidate_hud();
                self.cur().send(&HostMsg::Note {
                    text: format!("session: in-game performance HUD set to {}", mode.as_pref()),
                });
                self.shell.ui.show_toast(
                    peerparty_launcher_rt::t!("perf.toast_hud_mode", mode = mode.label()),
                    peerparty_launcher_ui_kit::theme::ACCENT_HI,
                );
            }
            ShellAction::SetPerfHudGraph(on) => {
                self.prefs.edit_if(|p| {
                    if p.perf_hud_graph == on {
                        false
                    } else {
                        p.perf_hud_graph = on;
                        true
                    }
                });
                self.save_prefs();
                self.perf.platform_hud.invalidate_hud();
            }
            ShellAction::ApplyPerfPreset(preset) => {
                use perf::PerfPreset;
                let mut follow = Vec::new();
                match preset {
                    PerfPreset::Native => {
                        follow.push(ShellAction::SetSync(StudioSync::Full));
                        follow.push(ShellAction::SetFpsCap(0));
                        follow.push(ShellAction::SetRenderScale(100));
                        follow.push(ShellAction::SetUpscale(true));
                    }
                    PerfPreset::Balanced => {
                        follow.push(ShellAction::SetSync(StudioSync::Full));
                        follow.push(ShellAction::SetFpsCap(0));
                        follow.push(ShellAction::SetRenderScale(85));
                        follow.push(ShellAction::SetUpscale(true));
                    }
                    PerfPreset::Performance => {
                        follow.push(ShellAction::SetSync(StudioSync::Full));
                        follow.push(ShellAction::SetFpsCap(60));
                        follow.push(ShellAction::SetRenderScale(75));
                        follow.push(ShellAction::SetUpscale(true));
                        if !*self.perf.priority_boost {
                            follow.push(ShellAction::SetPriorityBoost(true));
                        }
                    }
                    PerfPreset::Quiet => {
                        follow.push(ShellAction::SetSync(StudioSync::Half));
                        follow.push(ShellAction::SetRenderScale(65));
                        follow.push(ShellAction::SetUpscale(true));
                    }
                }
                self.perf.pane_fps_caps.set(Vec::new());
                self.apply_shell_actions(follow);
                self.shell.ui.show_toast(
                    peerparty_launcher_rt::t!("perf.toast_preset", preset = preset.label()),
                    peerparty_launcher_ui_kit::theme::GOOD,
                );
            }
            ShellAction::ApplyPerfFix(fix) => {
                use perf::PerfFix;
                let follow = match fix {
                    PerfFix::LockSharedFps(fps) => {
                        self.perf.pane_fps_caps.set(Vec::new());
                        vec![ShellAction::SetFpsCap(fps)]
                    }
                    PerfFix::SetRenderScale(pct) => vec![
                        ShellAction::SetRenderScale(pct),
                        ShellAction::SetUpscale(true),
                    ],
                    PerfFix::SetHalfRefresh => {
                        self.perf.pane_fps_caps.set(Vec::new());
                        vec![ShellAction::SetSync(StudioSync::Half)]
                    }
                    PerfFix::EnableVramBudget => vec![ShellAction::SetVramBudget(true)],
                    PerfFix::EnableCpuBalance => vec![ShellAction::SetCpuBalance(true)],
                    PerfFix::EnablePriorityBoost => vec![ShellAction::SetPriorityBoost(true)],
                };
                self.apply_shell_actions(follow);
            }
            ShellAction::SavePerfDefaults => {
                let key = self.prefs.key.clone();
                let sync_on = *self.perf.sync_frames;
                let fps = *self.perf.fps_cap;
                let scale = self
                    .compositor
                    .as_ref()
                    .map_or(100, CompositorWindow::render_scale);
                let upscale = self
                    .compositor
                    .as_ref()
                    .is_none_or(CompositorWindow::upscale);
                let vram_on = *self.perf.vram_budget_saved;
                let cpu_on = *self.perf.cpu_balance_live;
                peerparty_launcher_rt::store::Settings::update(|s| {
                    let g = s.games.entry(key).or_default();
                    g.split_no_sync = !sync_on;
                    g.split_fps = fps;
                    g.split_render_scale = scale;
                    g.split_no_upscale = !upscale;
                    g.split_no_vram_budget = !vram_on;
                    g.split_no_cpu_balance = !cpu_on;
                });
                let scale_lbl = if scale == peerparty_protocol::session::RENDER_SCALE_AUTO {
                    "Auto".to_string()
                } else {
                    format!("{scale}%")
                };
                self.cur().send(&HostMsg::Note {
                    text: format!("session: saved performance settings as game defaults (scale={scale_lbl}, upscale={upscale}, sync={sync_on})"),
                });
                self.shell.ui.show_toast(
                    peerparty_launcher_rt::t!("perf.toast_saved_defaults"),
                    peerparty_launcher_ui_kit::theme::GOOD,
                );
            }
            _ => {}
        }
    }

    pub(super) fn apply_studio_action(&mut self, action: StudioAction) {
        match action {
            StudioAction::Preview(slots) => {
                if let Some(c) = self.compositor.as_mut() {
                    c.preview_slots(slots, &self.instances);
                }
            }
            StudioAction::Commit(slots) => {
                let host_mon = self.shell.monitor.unwrap_or(0);
                let mut affected = Vec::new();
                if let Some(c) = self.compositor.as_mut() {
                    let old_slots = c.slots().to_vec();
                    let multi_mon = c.monitors().len() > 1;
                    if multi_mon {
                        for (i, inst) in self
                            .instances
                            .iter()
                            .take(self.overlay.panes.len())
                            .enumerate()
                        {
                            if inst.is_gone() {
                                continue;
                            }
                            let old_s = old_slots.get(i).copied();
                            let new_s = slots.get(i).copied();
                            if old_s != new_s
                                && (old_s.is_some_and(|s| s.monitor as usize != host_mon)
                                    || new_s.is_some_and(|s| s.monitor as usize != host_mon))
                            {
                                affected.push(i);
                            }
                        }
                    }
                    c.set_zoomed(false);
                    c.set_layout(LayoutPreset::Slots(slots));
                }
                self.reconcile_pane_overlay_monitors();
                self.update_capture();
                if self.prefs.toasts {
                    for i in affected {
                        self.overlay.panes[i]
                            .overlay
                            .toast("Layout updated", "Pane arrangement changed");
                    }
                }
                self.sync_audio_monitors();
                self.panes_stale = true;
            }
            StudioAction::Preset(preset) => {
                if let Some(c) = self.compositor.as_mut() {
                    c.set_zoomed(false);
                    c.set_layout(preset);
                }
                self.reconcile_pane_overlay_monitors();
                self.update_capture();
                self.sync_audio_monitors();
                self.panes_stale = true;
            }
            StudioAction::ToggleMute(i) => {
                if let Some(inst) = self.instances.get(i) {
                    let muted = self.audio.get_mut().toggle_slot(i, inst.pid);
                    let msg = if muted {
                        format!("session: muted player {}'s game audio", i + 1)
                    } else {
                        format!("session: unmuted player {}'s game audio", i + 1)
                    };
                    inst.send(&HostMsg::Note { text: msg });
                    self.layout_studio.dirty = true;
                }
            }
            StudioAction::ToggleZoom(i) => {
                if i < self.instances.len() && !self.instances[i].is_gone() {
                    self.set_focus(i);
                    if let Some(c) = self.compositor.as_mut() {
                        let same = c.zoomed() && c.focused() == i;
                        c.focus_pane(i);
                        c.set_zoomed(!same);
                    }
                    self.panes_stale = true;
                    self.close_layout_studio();
                }
            }
            StudioAction::SetSync(mode) => {
                self.clear_auto_fps_cap("manual VSync change");
                let on = mode.is_on();
                self.perf.sync_frames.set(on);
                match mode {
                    StudioSync::Full | StudioSync::Off => {
                        if self.perf.fps_cap.sync_divisor() > 1 {
                            self.perf
                                .fps_cap
                                .set(peerparty_launcher_rt::launch_types::FpsCap::Display);
                        }
                    }
                    StudioSync::Half => {
                        self.perf
                            .fps_cap
                            .set(peerparty_launcher_rt::launch_types::FpsCap::Divisor(2));
                    }
                    StudioSync::Third => {
                        self.perf
                            .fps_cap
                            .set(peerparty_launcher_rt::launch_types::FpsCap::Divisor(3));
                    }
                }
                let interval = if on {
                    self.perf.fps_cap.sync_divisor()
                } else {
                    0
                };
                if let Some(c) = self.compositor.as_mut() {
                    c.set_sync_interval(interval);
                }
                for (i, inst) in self.instances.iter().enumerate() {
                    inst.set_sync(on);
                    inst.set_fps_cap(self.effective_fps_cap_for(i), on, self.pane_refresh_hz(i));
                }
                let msg = match mode {
                    StudioSync::Full => "session: VSync set to full display refresh",
                    StudioSync::Half => "session: VSync set to 1/2 display refresh",
                    StudioSync::Third => "session: VSync set to 1/3 display refresh",
                    StudioSync::Off => {
                        "session: VSync turned off (copies render at their own frame rate)"
                    }
                };
                self.cur().send(&HostMsg::Note { text: msg.into() });
                let short = match mode {
                    StudioSync::Full => "Full refresh",
                    StudioSync::Half => "1/2 refresh",
                    StudioSync::Third => "1/3 refresh",
                    StudioSync::Off => "Off",
                };
                self.toast_other_monitors("VSync updated", short);
                self.layout_studio.dirty = true;
            }
            StudioAction::Save(slots) => {
                if let Some(c) = self.compositor.as_mut() {
                    c.set_zoomed(false);
                    c.set_layout(LayoutPreset::Slots(slots.clone()));
                }
                self.reconcile_pane_overlay_monitors();
                self.update_capture();
                self.save_custom_layout(&slots);
                self.sync_audio_monitors();
                self.panes_stale = true;
            }
            StudioAction::Close => self.close_layout_studio(),
        }
    }

    /// Pushes each pane's current display connector name to the Linux audio router so
    /// per-display routing follows screen swaps, presets, and dock/undock hotplugs.
    pub(super) fn sync_audio_monitors(&mut self) {
        let total = self.stagger.total_count.max(self.instances.len());
        platform::sync_audio_monitors(&mut self.audio, self.compositor.as_ref(), total);
    }
}
