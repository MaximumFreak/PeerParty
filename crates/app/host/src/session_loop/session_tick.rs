use std::time::Instant;

use peerparty_protocol::ipc::HostMsg;

use super::super::*;
use crate::state::SESSION_KEYS;
use peerparty_display::desktop;

/// Focus and hotkey actions collected during a single `session_tick` pass.
#[derive(Default)]
pub(super) struct SessionKeyActions {
    pub focus: Option<usize>,
    pub keyed: Option<usize>,
    pub toggle_studio: bool,
    pub cycle_hud: bool,
    pub layout_cycled: bool,
    pub panes_stale: bool,
}

impl ClosePhase {
    /// Earliest escalation deadline for an active shutdown phase.
    pub(in super::super) fn idle_deadline(self) -> Option<Instant> {
        match self {
            ClosePhase::Idle => None,
            ClosePhase::Waiting { since } => Some(since + CLOSE_WAIT),
            ClosePhase::Escalated { at } => Some(at + FORCE_CLOSE_WAIT),
        }
    }

    /// Advances graceful-close -> force-terminate -> detach escalation for the session.
    /// Returns `false` once remaining copies are detached so `session_tick` exits early.
    pub(in super::super) fn advance(
        close: &mut Tracked<ClosePhase>,
        pending_switch_args: &mut Option<Vec<String>>,
        compositor: &mut CompositorWindow,
        instances: &mut [InstanceConn],
    ) -> bool {
        let window_close = compositor.take_close_requested();
        let close_all = peerparty_rt::shell_state::take_close_asked();
        if window_close || close_all {
            *pending_switch_args = None;
            crate::session_handoff::clear_pending_switch_game();
            let how = if window_close {
                "the session's window was closed"
            } else {
                "Close all in PeerParty's window"
            };
            match **close {
                ClosePhase::Idle => {
                    compositor.close_instances(instances, how);
                    close.set(ClosePhase::Waiting {
                        since: Instant::now(),
                    });
                }
                ClosePhase::Waiting { .. } => {
                    // Asked again while they close: ended now.
                    close.set(ClosePhase::Escalated { at: Instant::now() });
                    compositor
                        .terminate_instances(instances, &format!("{how} again while closing"));
                }
                ClosePhase::Escalated { .. } => {}
            }
        } else if let ClosePhase::Waiting { since } = **close
            && since.elapsed() >= CLOSE_WAIT
        {
            close.set(ClosePhase::Escalated { at: Instant::now() });
            compositor.terminate_instances(
                instances,
                &format!(
                    "still running {} s after being asked to close",
                    CLOSE_WAIT.as_secs()
                ),
            );
        } else if let ClosePhase::Escalated { at } = **close
            && at.elapsed() >= FORCE_CLOSE_WAIT
        {
            compositor.terminate_instances(
                instances,
                &format!(
                    "still alive {} s after force close; detaching",
                    FORCE_CLOSE_WAIT.as_secs()
                ),
            );
            peerparty_rt::logging::shell_note(&format!(
                "session: detaching remaining copy(ies) {}s after force close so session can exit",
                FORCE_CLOSE_WAIT.as_secs()
            ));
            for inst in instances {
                if !inst.is_gone() {
                    inst.end();
                }
            }
            return false;
        }
        true
    }
}

/// Whether session key `k` (`SESSION_KEYS`) does anything: with one copy on screen only
/// the HUD's `P` does, as the layout and pane keys have nothing to act on.
pub(super) fn session_key_acts(k: usize, single_copy: bool) -> bool {
    !single_copy || SESSION_KEYS.get(k).copied() == Some(0x50)
}

/// Consumes compositor pane clicks and polls `Ctrl+Alt+<key>` split-screen session
/// hotkeys (layout cycle, zoom toggle, Layout Studio, player focus, and HUD cycle).
pub(super) fn poll_session_focus_and_hotkeys(
    compositor: &mut CompositorWindow,
    focus: usize,
    shell_on: bool,
    instances: &[InstanceConn],
    routing: &InputRoutingState,
    overlay: &mut OverlayController,
    shell: &mut ShellState,
) -> SessionKeyActions {
    let click = compositor.take_click_with_monitor();
    let clicked_pane = if *routing.kbm_off || shell_on {
        None
    } else {
        click.and_then(|(m, x, y)| compositor.pane_at_on(m, x, y))
    };
    let has_kbm = routing
        .profiles
        .iter()
        .any(InstanceInputs::wants_shared_kbm_focus);
    let mut actions = SessionKeyActions {
        focus: clicked_pane
            .filter(|&i| !(has_kbm && routing.inputs.get(i).is_some_and(SlotInput::is_controller))),
        ..Default::default()
    };
    // A focus asked for by Ctrl+Alt+1–9: said in that pane (outside a zoom nothing on
    // screen changes, so the keys seemed to do nothing).
    let chord = session_chord_active(ctrl_alt(down), || {
        (compositor.hwnd() != 0 && desktop::in_front(std::process::id()))
            || instances.iter().any(|i| i.in_front())
    });
    if !chord && !overlay.nav.session_keys.as_array().iter().any(|&b| b) {
        return actions;
    }
    for (k, vk) in SESSION_KEYS.iter().enumerate() {
        if overlay.nav.session_keys.update(k, chord && down(*vk))
            && session_key_acts(k, shell.ui.single_copy())
        {
            match k {
                0 => {
                    compositor.cycle_layout();
                    let text = format!("session: the {} layout", compositor.layout().as_str());
                    if let Some(inst) = instances.get(focus) {
                        inst.send(&HostMsg::Note { text });
                    }
                    if shell.ui.is_visible() || shell.studio.active {
                        let slots = compositor.slots().to_vec();
                        if shell.ui.is_visible() && shell.studio.active {
                            shell.ui.studio.set_slots(slots.clone());
                            shell.studio.set_slots(slots);
                        } else if shell.ui.is_visible() {
                            shell.ui.studio.set_slots(slots);
                        } else {
                            shell.studio.set_slots(slots);
                        }
                    }
                    actions.layout_cycled = true;
                    actions.panes_stale = true;
                }
                1 => {
                    compositor.set_zoomed(!compositor.zoomed());
                    let text = if compositor.zoomed() {
                        format!(
                            "session: player {}'s pane zoomed onto the whole window: its game is told the window's size",
                            compositor.focused() + 1
                        )
                    } else {
                        format!(
                            "session: back to the {} layout from the zoom",
                            compositor.layout().as_str()
                        )
                    };
                    if let Some(inst) = instances
                        .get(compositor.focused())
                        .or_else(|| instances.get(focus))
                    {
                        peerparty_rt::logging::note_for_slot(inst.pid, Some(inst.spec.slot), &text);
                    }
                    actions.panes_stale = true;
                }
                20 => {
                    actions.toggle_studio = true;
                }
                21 | 22 => {
                    actions.focus = Some(9);
                    actions.keyed = Some(9);
                }
                23 | 24 => {
                    let len = instances.len();
                    if len > 1 {
                        let step = if k == 24 { 1 } else { len - 1 };
                        for offset in 1..=len {
                            let cand = (focus + offset * step) % len;
                            if instances.get(cand).is_some_and(|inst| !inst.is_gone()) {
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
    }
    actions
}

/// Runs compositor maintenance and drains per-pane diagnostic notes into copy logs.
pub(super) fn maintain_compositor_and_notes(
    compositor: Option<&mut CompositorWindow>,
    instances: &[InstanceConn],
    stagger: &StaggerState,
    pending_scratch: &mut Vec<u32>,
) {
    pending_scratch.clear();
    pending_scratch.extend(stagger.pending_spawns.iter().copied());
    if let Some(c) = compositor {
        c.maintain(instances, pending_scratch);
        // What changed in the panes, into each copy's log (a pane whose copy hasn't
        // started yet: player 1's).
        for (i, line) in c.take_notes() {
            if let Some(inst) = instances.get(i).or(instances.first()) {
                peerparty_rt::logging::note_for_slot(inst.pid, Some(inst.spec.slot), &line);
            }
        }
    }
}

/// The keyboard and mouse messages the session's window got, to the focused copy's
/// window (a click on another pane focuses it). Returns the clicked pane index if focus
/// should move to it.
pub(in super::super) fn forward_queued_input(
    focus: usize,
    overlay_open: bool,
    routing: &InputRoutingState,
    instances: &[InstanceConn],
    compositor: Option<&mut CompositorWindow>,
    can_click_scratch: &mut Vec<bool>,
) -> Option<usize> {
    let any_pinned_kb = routing.profiles.iter().enumerate().any(|(i, p)| {
        !instances.get(i).is_some_and(|inst| inst.is_gone())
            && p.mode != InstanceInputMode::WatchOnly
            && matches!(p.keyboard, KbmDeviceBinding::Pinned(_))
    });
    let focus_kb_shared = routing.profiles.get(focus).is_none_or(|p| {
        p.mode != InstanceInputMode::WatchOnly && p.keyboard == KbmDeviceBinding::Shared
    });
    let focus_ms_shared = routing.profiles.get(focus).is_none_or(|p| {
        p.mode != InstanceInputMode::WatchOnly && p.mouse == KbmDeviceBinding::Shared
    });
    let forward_kb = !overlay_open && !*routing.kbm_off && !any_pinned_kb && focus_kb_shared;
    let forward_mouse = !overlay_open
        && !*routing.kbm_off
        && !routing.multi_mouse_active(focus, instances)
        && focus_ms_shared;
    let has_kbm = routing
        .profiles
        .iter()
        .any(InstanceInputs::wants_shared_kbm_focus);
    can_click_scratch.clear();
    for i in 0..instances.len() {
        can_click_scratch
            .push(!(has_kbm && routing.inputs.get(i).is_some_and(SlotInput::is_controller)));
    }
    let clicked_focus = match compositor {
        Some(c) => c.forward_input(
            focus,
            forward_kb,
            forward_mouse,
            can_click_scratch,
            instances,
        ),
        None => None,
    };
    clicked_focus.filter(|&i| i != focus && instances.get(i).is_some_and(|inst| !inst.is_gone()))
}

fn session_chord_active(ctrl_alt_down: bool, is_front: impl FnOnce() -> bool) -> bool {
    ctrl_alt_down && is_front()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_chord_active_short_circuits_foreground_probe() {
        let mut probed = 0usize;
        assert!(!session_chord_active(false, || {
            probed += 1;
            true
        }));
        assert_eq!(probed, 0);

        assert!(session_chord_active(true, || {
            probed += 1;
            true
        }));
        assert_eq!(probed, 1);

        assert!(!session_chord_active(true, || {
            probed += 1;
            false
        }));
        assert_eq!(probed, 2);
    }
}
