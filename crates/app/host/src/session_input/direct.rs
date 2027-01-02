use peerparty_input::{input_hub, pad};
use peerparty_protocol::ipc::HostMsg;
use peerparty_shell_ui as shell_ui;

use crate::{
    CompositorWindow, InputHub, InputRoutingState, InstanceConn, InstanceInputMode, InstanceInputs,
    KbmDeviceBinding, PadFrame, PadPortBinding, SlotInput, platform,
};

/// Typed outcome returned by `InputRoutingState::apply_shell_action`.
#[derive(Default)]
pub(crate) struct InputShellActionOutcome {
    pub(crate) sync_direct: bool,
    pub(crate) update_capture: bool,
    pub(crate) toast_other_monitors: Option<(&'static str, &'static str)>,
}

pub(crate) struct DirectRoutingArgs<'a> {
    pub(crate) front: bool,
    pub(crate) focus: usize,
    pub(crate) shell_on: bool,
    pub(crate) shell_mon: usize,
    pub(crate) instances: &'a mut [InstanceConn],
    pub(crate) compositor: Option<&'a CompositorWindow>,
}

impl InputRoutingState {
    /// Pushes updated pinned KB/M targets and the active shared-mouse target to the
    /// dedicated high-priority Raw Input thread whenever assignments, focus, target HWNDs,
    /// client sizes, or pause state change.
    pub(crate) fn sync_direct_routing(
        &mut self,
        args: DirectRoutingArgs<'_>,
        input: &mut InputHub,
        is_blocked: impl Fn(usize) -> bool,
    ) {
        let DirectRoutingArgs {
            front,
            focus,
            shell_on,
            shell_mon,
            instances,
            compositor,
        } = args;
        // Per-instance `active` already blocks only instances blocked by an open UI layer
        // (`pane_blocked_by_ui`) or WatchOnly; global `paused` applies only when the session
        // leaves foreground or KB/M is off so unblocked monitors stay live while `ShellUi` is open.
        let paused = !front || *self.kbm_off;
        let multi_mouse = self.multi_mouse_active(focus, instances);
        let has_session = compositor.is_some();
        let mut sig = u64::from(paused) | (u64::from(multi_mouse) << 1);
        let mut any_routing = false;
        let mut shared_mouse_idx: Option<usize> = None;
        for (i, prof) in self.profiles.iter().enumerate() {
            let has_block = instances.get(i).is_some_and(|inst| inst.input.is_some());
            if !has_block {
                continue;
            }
            let is_pinned_kb = matches!(prof.keyboard, KbmDeviceBinding::Pinned(_));
            let is_pinned_ms = matches!(prof.mouse, KbmDeviceBinding::Pinned(_));
            let is_shared_ms = has_session && i == focus && prof.mouse == KbmDeviceBinding::Shared;
            if !is_pinned_kb && !is_pinned_ms && !is_shared_ms {
                continue;
            }
            let hwnd = compositor.and_then(|c| c.source_hwnd(i)).unwrap_or(0);
            let active = prof.mode != InstanceInputMode::WatchOnly
                && instances.get(i).is_some_and(|inst| !inst.is_gone())
                && !is_blocked(i);
            if let KbmDeviceBinding::Pinned(k) = prof.keyboard {
                any_routing = true;
                let h = k
                    ^ ((i as u64).rotate_left(29))
                    ^ ((hwnd as u64).rotate_left(13))
                    ^ (u64::from(active) << 3);
                sig = sig.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(h ^ 1);
            }
            if is_pinned_ms || is_shared_ms {
                let wake_raw = platform::gpu_wake_raw(compositor, i);
                let (cw, ch) = instances
                    .get(i)
                    .and_then(|inst| inst.screen_size())
                    .unwrap_or((1280, 720));
                if let KbmDeviceBinding::Pinned(m) = prof.mouse {
                    any_routing = true;
                    let pinned_vc = multi_mouse
                        || (shell_on
                            && active
                            && compositor.is_some_and(|c| c.pane_monitor(i) != shell_mon));
                    let h = m.rotate_left(5)
                        ^ ((i as u64).rotate_left(31))
                        ^ ((hwnd as u64).rotate_left(19))
                        ^ ((wake_raw as u64).rotate_left(7))
                        ^ (u64::from(cw) << 16)
                        ^ u64::from(ch)
                        ^ (u64::from(active) << 4)
                        ^ (u64::from(pinned_vc) << 6);
                    sig = sig.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(h ^ 2);
                } else {
                    any_routing = true;
                    shared_mouse_idx = Some(i);
                    let h = ((i as u64).rotate_left(33))
                        ^ ((hwnd as u64).rotate_left(21))
                        ^ ((wake_raw as u64).rotate_left(7))
                        ^ (u64::from(cw) << 16)
                        ^ u64::from(ch)
                        ^ (u64::from(active) << 5);
                    sig = sig.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(h ^ 3);
                }
            }
        }
        if !any_routing && !self.direct_active {
            return;
        }
        if any_routing && self.direct_active && sig == self.direct_sig {
            return;
        }
        self.direct_sig = if any_routing { sig } else { 0 };
        self.direct_active = any_routing;
        let mut routing = std::mem::take(&mut self.direct_routing_buf);
        routing.keyboards.clear();
        routing.mice.clear();
        routing.shared_mouse = None;
        routing.paused = paused;
        for i in 0..self.profiles.len() {
            let Some(prof) = self.profiles.get(i) else {
                continue;
            };
            let is_pinned_kb = matches!(prof.keyboard, KbmDeviceBinding::Pinned(_));
            let is_pinned_ms = matches!(prof.mouse, KbmDeviceBinding::Pinned(_));
            let is_shared_ms = shared_mouse_idx == Some(i);
            let Some(inst) = instances.get_mut(i) else {
                continue;
            };
            if !is_pinned_kb && !is_pinned_ms && !is_shared_ms {
                if let Some(block) = inst.input.as_mut() {
                    block.set_direct_mouse(false);
                }
                continue;
            }
            let blocked = is_blocked(i);
            let hwnd = compositor.and_then(|c| c.source_hwnd(i)).unwrap_or(0);
            let (cw, ch) = if is_pinned_ms || is_shared_ms {
                inst.screen_size().unwrap_or((1280, 720))
            } else {
                (1280, 720)
            };
            let gone = inst.is_gone();
            let Some(block) = inst.input.as_mut() else {
                continue;
            };
            let active = prof.mode != InstanceInputMode::WatchOnly && !gone && !blocked;
            if let KbmDeviceBinding::Pinned(kb_key) = prof.keyboard {
                routing.keyboards.insert(
                    kb_key,
                    input_hub::DirectKbTarget {
                        instance_idx: i,
                        mapping: block.mapping(),
                        hwnd,
                        active,
                    },
                );
            }
            let is_direct_mouse = if let KbmDeviceBinding::Pinned(ms_key) = prof.mouse {
                // Force virtual cursor on unblocked pinned mice on other monitors while `ShellUi`
                // is open so they never yank `ShellUi`'s hardware cursor.
                let pinned_vc = multi_mouse
                    || (shell_on
                        && active
                        && compositor.is_some_and(|c| c.pane_monitor(i) != shell_mon));
                routing.mice.insert(
                    ms_key,
                    platform::make_direct_mouse_target(
                        compositor,
                        i,
                        block,
                        hwnd,
                        (cw, ch),
                        pinned_vc,
                        active,
                    ),
                );
                true
            } else if is_shared_ms {
                routing.shared_mouse = Some(platform::make_direct_mouse_target(
                    compositor,
                    i,
                    block,
                    hwnd,
                    (cw, ch),
                    multi_mouse,
                    active,
                ));
                true
            } else {
                false
            };
            block.set_direct_mouse(is_direct_mouse);
        }
        if let Some(mut recycled) = input.swap_direct_routing(routing) {
            recycled.keyboards.clear();
            recycled.mice.clear();
            recycled.shared_mouse = None;
            self.direct_routing_buf = recycled;
        }
    }

    /// What each player plays with, for a session just started: each one's said in
    /// their game's log, returning the pane index that should receive initial KB/M focus.
    pub(crate) fn set_inputs(
        &mut self,
        mut inputs: Vec<SlotInput>,
        stagger_total: usize,
        instances: &[InstanceConn],
        input: &mut InputHub,
        pads: &mut PadFrame,
    ) -> Option<usize> {
        let total = stagger_total.max(instances.len());
        inputs.resize(total, SlotInput::Auto);
        self.inputs.set(inputs);
        self.rebuild_seat_map(stagger_total, instances.len(), input, pads);
        let has_kbm = self
            .profiles
            .iter()
            .any(InstanceInputs::wants_shared_kbm_focus);
        for (k, inst) in instances.iter().enumerate() {
            let what = match self.inputs.get(k) {
                Some(SlotInput::Auto) | None => "a controller (the first one used that no other player has), and the keyboard and mouse while their pane has the focus".to_string(),
                Some(SlotInput::KeyboardMouse) => "the keyboard and mouse, never a controller".to_string(),
                Some(SlotInput::Controller) if has_kbm => "a controller (clicking their pane won't pull the keyboard and mouse onto it; Ctrl+Alt+1-9 still can)".to_string(),
                Some(SlotInput::Controller) => "a controller; the keyboard and mouse only while their pane has the focus".to_string(),
                Some(SlotInput::Device(pin)) if has_kbm => format!("pinned device {} (clicking their pane won't pull the keyboard and mouse onto it; Ctrl+Alt+1-9 still can)", pin.to_token()),
                Some(SlotInput::Device(pin)) => format!("pinned device {}; the keyboard and mouse only while their pane has the focus", pin.to_token()),
                Some(SlotInput::Custom(p)) => format!("custom profile {}", p.to_token()),
            };
            inst.send(&HostMsg::Note {
                text: format!("input: player {} plays with {what}", k + 1),
            });
        }
        if let Some(k) = self
            .profiles
            .iter()
            .position(InstanceInputs::wants_shared_kbm_focus)
            && let Some(inst) = instances.get(k)
        {
            inst.send(&HostMsg::Note {
                text: format!(
                    "input: the session starts with player {}'s pane focused: theirs are the keyboard and mouse",
                    k + 1
                ),
            });
            return Some(k);
        }
        None
    }

    /// Live mid-session update of instance `k`'s composable `InstanceInputs` profile
    /// (called from the live Input Stage / Overlay without restarting any game copy).
    pub(crate) fn apply_live_profile(
        &mut self,
        k: usize,
        profile: InstanceInputs,
        stagger_total: usize,
        instances: &[InstanceConn],
        input: &mut InputHub,
        pads: &mut PadFrame,
    ) {
        if k >= stagger_total.max(instances.len()) {
            return;
        }
        // Deduplicate pinned keyboard, mouse, or controller from other instances.
        let pinned_kb = match profile.keyboard {
            KbmDeviceBinding::Pinned(id) => Some(id),
            _ => None,
        };
        let pinned_ms = match profile.mouse {
            KbmDeviceBinding::Pinned(id) => Some(id),
            _ => None,
        };
        let pinned_pads: Vec<pad::DevicePin> = profile
            .pads
            .iter()
            .filter_map(|p| match *p {
                PadPortBinding::Pinned(pin) => Some(pin),
                _ => None,
            })
            .collect();
        let mut next_inputs = self.inputs.clone();
        for (j, slot) in next_inputs.iter_mut().enumerate() {
            if j == k {
                continue;
            }
            let mut other = slot.to_profile();
            let mut changed = false;
            if let Some(id) = pinned_kb
                && other.keyboard == KbmDeviceBinding::Pinned(id)
            {
                other.keyboard = KbmDeviceBinding::None;
                changed = true;
            }
            if let Some(id) = pinned_ms
                && other.mouse == KbmDeviceBinding::Pinned(id)
            {
                other.mouse = KbmDeviceBinding::None;
                changed = true;
            }
            if !pinned_pads.is_empty() {
                let before = other.pads.len();
                other.pads.retain(
                    |p| !matches!(p, PadPortBinding::Pinned(pin) if pinned_pads.contains(pin)),
                );
                if other.pads.len() != before {
                    changed = true;
                }
            }
            if changed {
                *slot = other.into_slot_input();
            }
        }
        let token = profile.to_token();
        if next_inputs.len() <= k {
            next_inputs.resize(k + 1, SlotInput::Auto);
        }
        if let Some(slot) = next_inputs.get_mut(k) {
            *slot = profile.into_slot_input();
        }
        self.inputs.set(next_inputs);
        self.rebuild_seat_map(stagger_total, instances.len(), input, pads);
        if let Some(inst) = instances.get(k) {
            inst.send(&HostMsg::Note {
                text: format!(
                    "input: live profile updated for player {} -> {token}",
                    k + 1
                ),
            });
        }
    }

    /// Applies an input-routing `ShellAction` and returns typed side-effect flags for the host.
    pub(crate) fn apply_shell_action(
        &mut self,
        act: shell_ui::ShellAction,
        stagger_total: usize,
        instances: &[InstanceConn],
        cur: &InstanceConn,
        input: &mut InputHub,
        pads: &mut PadFrame,
    ) -> InputShellActionOutcome {
        use shell_ui::ShellAction;
        let mut out = InputShellActionOutcome::default();
        match act {
            ShellAction::ToggleKbmOff => {
                self.kbm_off.set(!*self.kbm_off);
                self.direct_sig = 0;
                out.sync_direct = true;
                cur.send(&HostMsg::Note {
                    text: format!(
                        "input: keyboard and mouse in games turned {}",
                        if *self.kbm_off { "off" } else { "on" }
                    ),
                });
                out.toast_other_monitors = Some((
                    if *self.kbm_off {
                        "Keyboard & mouse off"
                    } else {
                        "Keyboard & mouse on"
                    },
                    "Updated from Full Menu",
                ));
            }
            ShellAction::AssignInputDevice { target, ref device }
            | ShellAction::UnassignInputDevice { target, ref device } => {
                let is_assign = matches!(act, ShellAction::AssignInputDevice { .. });
                let total =
                    stagger_total
                        .max(instances.len())
                        .max(if is_assign { target + 1 } else { 0 });
                let mut profiles: Vec<InstanceInputs> =
                    self.inputs.iter().map(SlotInput::to_profile).collect();
                profiles.resize_with(total, InstanceInputs::auto);
                if is_assign {
                    peerparty_input::stage::assign_device_to_instance(
                        &mut profiles,
                        target,
                        device,
                    );
                } else {
                    peerparty_input::stage::unassign_device_from_instance(
                        &mut profiles,
                        target,
                        device,
                    );
                }
                self.inputs.set(
                    profiles
                        .into_iter()
                        .map(InstanceInputs::into_slot_input)
                        .collect(),
                );
                if is_assign
                    && matches!(
                        device,
                        peerparty_input::stage::StageDevice::Keyboard { .. }
                            | peerparty_input::stage::StageDevice::Mouse { .. }
                    )
                {
                    self.kbm_off.set(false);
                }
                self.rebuild_seat_map(stagger_total, instances.len(), input, pads);
                out.sync_direct = true;
                out.update_capture = true;
                let (_, label) = device.name_entry();
                let verb = if is_assign { "assigned" } else { "unassigned" };
                let prep = if is_assign { "to" } else { "from" };
                cur.send(&HostMsg::Note {
                    text: format!("input: {verb} {label} {prep} player {}", target + 1),
                });
            }
            ShellAction::SetLiveProfile { target, profile } => {
                if matches!(profile.keyboard, KbmDeviceBinding::Pinned(_))
                    || matches!(profile.mouse, KbmDeviceBinding::Pinned(_))
                {
                    self.kbm_off.set(false);
                }
                self.apply_live_profile(target, profile, stagger_total, instances, input, pads);
                out.sync_direct = true;
                out.update_capture = true;
            }
            ShellAction::ApplyLivePreset(preset) => {
                let total = stagger_total.max(instances.len());
                let mut next = preset;
                next.resize_with(total, InstanceInputs::auto);
                if next.iter().any(|p| {
                    matches!(p.keyboard, KbmDeviceBinding::Pinned(_))
                        || matches!(p.mouse, KbmDeviceBinding::Pinned(_))
                }) {
                    self.kbm_off.set(false);
                }
                self.inputs.set(
                    next.into_iter()
                        .map(InstanceInputs::into_slot_input)
                        .collect(),
                );
                self.rebuild_seat_map(stagger_total, instances.len(), input, pads);
                out.sync_direct = true;
                out.update_capture = true;
                cur.send(&HostMsg::Note {
                    text: "input: applied live input preset".into(),
                });
                out.toast_other_monitors = Some((
                    "Input preset applied",
                    "Controller and keyboard assignments updated",
                ));
            }
            _ => {}
        }
        out
    }
}
