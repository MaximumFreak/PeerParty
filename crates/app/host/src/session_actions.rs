use std::time::Instant;

use peerparty_protocol::ipc::HostMsg;

use super::*;
use peerparty_display::desktop;
use peerparty_shell_ui as shell_ui;

mod perf_actions;
mod studio;

pub(super) use studio::apply_studio_action;
#[cfg(test)]
pub(super) use studio::match_named_layout_preset;

#[derive(Default)]
pub(super) struct ShellActionEffects {
    pub(super) close_shell: Option<&'static str>,
    pub(super) close_studio: bool,
}

impl ShellActionEffects {
    fn merge(&mut self, other: Self) {
        if self.close_shell.is_none() {
            self.close_shell = other.close_shell;
        }
        self.close_studio |= other.close_studio;
    }
}

pub(super) fn apply_shell_actions(
    host: &mut SessionHost,
    actions: Vec<shell_ui::ShellAction>,
) -> ShellActionEffects {
    use shell_ui::ShellAction;
    let mut effects = ShellActionEffects::default();
    for act in actions {
        match act {
            ShellAction::Studio(sa) => {
                effects.close_studio |= apply_studio_action(host, sa);
            }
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
            ShellAction::ToggleMute(i) => {
                effects.close_studio |= apply_studio_action(host, StudioAction::ToggleMute(i));
            }
            #[cfg(unix)]
            ShellAction::SetAudioPerDisplay(on) => platform::set_audio_per_display(host, on),
            #[cfg(unix)]
            ShellAction::CyclePlayerAudioSink(i) => platform::cycle_player_audio_sink(host, i),
            ShellAction::ToggleZoom(i) => {
                effects.close_studio |= apply_studio_action(host, StudioAction::ToggleZoom(i));
            }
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
                        effects.close_shell = Some("Fix Firewall");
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
            | ShellAction::SavePerfDefaults => {
                effects.merge(apply_perf_shell_action(host, act));
            }
            ShellAction::CopyText(text) => host.send_cur(&HostMsg::Copy { text }),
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
    effects
}

fn apply_perf_shell_action(
    host: &mut SessionHost,
    act: shell_ui::ShellAction,
) -> ShellActionEffects {
    let mut out = ShellActionEffects::default();
    let focus_idx = *host.focus;
    let Some(cur) = host.instances.get(focus_idx) else {
        return out;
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
        out.merge(apply_shell_actions(host, effects.follow_up));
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
    out
}
