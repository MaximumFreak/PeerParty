use peerparty_protocol::ipc::HostMsg;

use super::*;
use peerparty_input::pad;
use peerparty_overlay as ui;

mod direct;
mod pointer;

pub(super) use direct::DirectRoutingArgs;
pub(super) use pointer::PointerUpdateArgs;

/// Typed outcome returned by `InputRoutingState::poll_pads`.
pub(super) struct PollPadsOutcome {
    pub view_changed: bool,
    pub seat_toasts: Vec<(usize, String)>,
}

/// Arguments passed to `InputRoutingState::poll_pads`.
pub(super) struct PollPadsArgs<'a> {
    pub(super) focus: usize,
    pub(super) stagger_total: usize,
    pub(super) has_compositor: bool,
    pub(super) toasts_enabled: bool,
    pub(super) instances: &'a [InstanceConn],
    pub(super) input: &'a mut InputHub,
    pub(super) pads_out: &'a mut PadFrame,
}

/// Whether controller seats are opened ahead of a first press: always with several
/// players, and for one alone only when it has several ports to seat them in.
pub(super) fn seats_held_open(players: usize, profiles: &[InstanceInputs]) -> bool {
    players > 1 || profiles.iter().any(|p| p.pads.len() > 1)
}

/// Flattened per-port seat metadata derived from per-instance input profiles.
pub(super) struct FlattenedSeats {
    pub(super) seat_map: Vec<Vec<usize>>,
    pub(super) pins: Vec<Option<pad::DevicePin>>,
    pub(super) explicit: Vec<bool>,
    pub(super) open: Vec<pad::Open>,
}

/// Flattens per-instance input profiles into sequential seat indices, pins, explicit
/// flags, and initial open states. When every instance has <= 1 pad port, flat seat
/// index equals instance index (matching classic 1-pad seating and tests).
pub(super) fn flatten_instance_inputs(profiles: &[InstanceInputs]) -> FlattenedSeats {
    let any_multi = profiles.iter().any(|p| p.pads.len() > 1);
    let mut seat_map: Vec<Vec<usize>> = Vec::with_capacity(profiles.len());
    let mut pins: Vec<Option<pad::DevicePin>> = Vec::new();
    let mut explicit: Vec<bool> = Vec::new();
    let mut open: Vec<pad::Open> = Vec::new();
    let push_binding = |binding: PadPortBinding,
                        is_watch: bool,
                        pins: &mut Vec<Option<pad::DevicePin>>,
                        explicit: &mut Vec<bool>,
                        open: &mut Vec<pad::Open>| {
        match binding {
            PadPortBinding::Auto => {
                pins.push(None);
                explicit.push(false);
            }
            PadPortBinding::AnyPad => {
                pins.push(None);
                explicit.push(true);
            }
            PadPortBinding::Pinned(pin) => {
                pins.push(Some(pin));
                explicit.push(true);
            }
        }
        open.push(if is_watch {
            pad::Open::No
        } else {
            pad::Open::Yes
        });
    };
    if !any_multi {
        for prof in profiles {
            let is_watch = prof.mode == InstanceInputMode::WatchOnly;
            let idx = pins.len();
            match prof.pads.first().copied() {
                Some(binding) => {
                    seat_map.push(vec![idx]);
                    push_binding(binding, is_watch, &mut pins, &mut explicit, &mut open);
                }
                None => {
                    seat_map.push(Vec::new());
                    pins.push(None);
                    explicit.push(false);
                    open.push(pad::Open::No);
                }
            }
        }
    } else {
        for prof in profiles {
            let is_watch = prof.mode == InstanceInputMode::WatchOnly;
            let mut ports = Vec::with_capacity(prof.pads.len());
            for &binding in prof
                .pads
                .iter()
                .take(peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE)
            {
                ports.push(pins.len());
                push_binding(binding, is_watch, &mut pins, &mut explicit, &mut open);
            }
            seat_map.push(ports);
        }
    }
    FlattenedSeats {
        seat_map,
        pins,
        explicit,
        open,
    }
}

impl InputController {
    pub(super) fn pane_pad(
        &self,
        i: usize,
        focus: usize,
        instances: &[InstanceConn],
        compositor: Option<&CompositorWindow>,
    ) -> u32 {
        self.routing
            .pane_pad(i, focus, instances, compositor, &self.pads)
    }

    pub(super) fn seats(
        &mut self,
        me: usize,
        focus: usize,
        instances: &[InstanceConn],
        has_compositor: bool,
    ) -> Option<ui::Seats> {
        self.routing
            .seats(me, focus, instances, has_compositor, &mut self.hub)
    }

    pub(super) fn sync_direct_routing(
        &mut self,
        args: DirectRoutingArgs<'_>,
        pane_blocked: impl Fn(usize) -> bool,
    ) {
        self.routing
            .sync_direct_routing(args, &mut self.hub, pane_blocked);
    }

    pub(super) fn set_inputs(
        &mut self,
        inputs: Vec<SlotInput>,
        total_count: usize,
        instances: &[InstanceConn],
    ) -> Option<usize> {
        self.routing.set_inputs(
            inputs,
            total_count,
            instances,
            &mut self.hub,
            &mut self.pads,
        )
    }

    pub(super) fn apply_live_profile(
        &mut self,
        k: usize,
        profile: InstanceInputs,
        total_count: usize,
        instances: &[InstanceConn],
    ) {
        self.routing.apply_live_profile(
            k,
            profile,
            total_count,
            instances,
            &mut self.hub,
            &mut self.pads,
        );
    }

    pub(super) fn poll_pads(
        &mut self,
        focus: usize,
        total_count: usize,
        has_compositor: bool,
        toasts_enabled: bool,
        instances: &[InstanceConn],
    ) -> PollPadsOutcome {
        self.routing.poll_pads(PollPadsArgs {
            focus,
            stagger_total: total_count,
            has_compositor,
            toasts_enabled,
            instances,
            input: &mut self.hub,
            pads_out: &mut self.pads,
        })
    }

    #[cfg(test)]
    pub(super) fn rebuild_seat_map(&mut self, total_count: usize, instance_count: usize) {
        self.routing
            .rebuild_seat_map(total_count, instance_count, &mut self.hub, &mut self.pads);
    }
}

impl InputRoutingState {
    /// Which running split-screen copy owns controller `pad_index` (if any).
    pub(super) fn instance_for_pad(instances: &[InstanceConn], pad_index: usize) -> Option<usize> {
        let want = u32::try_from(pad_index).ok()?;
        instances.iter().position(|inst| {
            !inst.is_gone()
                && matches!(
                    inst.spec.input_assignment,
                    InputAssignment::Controller { index } if index == want
                )
        })
    }

    /// Starts the session with keyboard and mouse kept from the games (controllers only),
    /// unless a player explicitly chose keyboard and mouse.
    pub(super) fn set_kbm_off(&mut self, off: bool, cur: &InstanceConn) {
        let any_explicit_kbm = self
            .profiles
            .iter()
            .any(|p| p.is_kbm_only() || p.has_pinned_kbm());
        if off && !any_explicit_kbm {
            self.kbm_off.set(true);
            cur.send(&HostMsg::Note {
                text: "input: keyboard and mouse to games are off (controllers only; overlay and Ctrl+Alt+1-4 still work)".into(),
            });
        }
    }

    /// Rebuilds `self.profiles` and `self.seat_map` from `self.inputs` and pushes
    /// flattened per-port pins and explicit flags to `Pads`.
    /// When every instance has <= 1 pad port, flat seat index equals instance index
    /// (100% compatible with classic 1-pad seating and tests). When any instance has >1
    /// pad ports, ports are flattened sequentially across instances.
    pub(super) fn rebuild_seat_map(
        &mut self,
        stagger_total: usize,
        instance_count: usize,
        input: &mut InputHub,
        pads: &mut PadFrame,
    ) {
        let total = stagger_total.max(instance_count).max(self.inputs.len());
        self.inputs.edit_if(|inputs| {
            if inputs.len() < total {
                inputs.resize(total, SlotInput::Auto);
                true
            } else {
                false
            }
        });
        let prev_seat_map = self.seat_map.clone();
        let profiles: Vec<InstanceInputs> = self.inputs.iter().map(SlotInput::to_profile).collect();
        let FlattenedSeats {
            seat_map,
            pins,
            explicit,
            ..
        } = flatten_instance_inputs(&profiles);
        self.profiles.set(profiles);
        let new_len = pins.len();
        if !prev_seat_map.is_empty() && prev_seat_map != seat_map {
            let mut old_to_new: Vec<(usize, usize)> = Vec::new();
            for (inst_idx, new_ports) in seat_map.iter().enumerate() {
                if let Some(old_ports) = prev_seat_map.get(inst_idx) {
                    for (port_idx, &new_flat) in new_ports.iter().enumerate() {
                        if let Some(&old_flat) = old_ports.get(port_idx) {
                            old_to_new.push((old_flat, new_flat));
                        }
                    }
                }
            }
            let mut new_per = vec![0u32; new_len];
            for &(old_flat, new_flat) in &old_to_new {
                if let Some(slot) = new_per.get_mut(new_flat)
                    && let Some(&b) = pads.per.get(old_flat)
                {
                    *slot = b;
                }
            }
            pads.per = new_per;
            input.remap_last_pads(new_len, &old_to_new);
            input.pads().remap_seats(new_len, &old_to_new);
        }
        self.seat_map.set(seat_map);
        let pad_ctl = input.pads();
        pad_ctl.set_pins(pins);
        pad_ctl.set_explicit_pads(explicit);
        self.direct_sig = 0; // force direct routing refresh
    }

    /// True when >= 2 distinct physical mice are simultaneously routed to different
    /// instances (activates GPU virtual cursors). Whenever <= 1 mouse is active—even if
    /// multiple keyboards are split—returns `false` so `POINTER_LIVE_OS` retains 0.0 ms
    /// hardware cursor latency.
    pub(super) fn multi_mouse_active(&self, focus: usize, instances: &[InstanceConn]) -> bool {
        let mut first_pinned: u64 = 0;
        let mut has_other_shared_mouse = false;
        for (i, prof) in self.profiles.iter().enumerate() {
            if instances.get(i).is_some_and(|inst| inst.is_gone())
                || prof.mode == InstanceInputMode::WatchOnly
            {
                continue;
            }
            match prof.mouse {
                KbmDeviceBinding::Pinned(k) => {
                    if first_pinned == 0 {
                        first_pinned = k;
                    } else if first_pinned != k {
                        return true;
                    }
                }
                KbmDeviceBinding::Shared => {
                    if !*self.kbm_off && focus == i {
                        has_other_shared_mouse = true;
                    }
                }
                KbmDeviceBinding::None => {}
            }
        }
        first_pinned != 0 && has_other_shared_mouse
    }

    /// True if any running, non-WatchOnly instance is not blocked by an open UI layer
    /// and receives keyboard or mouse input (either pinned KBM or shared KBM on `focus`).
    pub(super) fn has_unblocked_kbm_instance(
        &self,
        focus: usize,
        instances: &[InstanceConn],
        is_blocked: impl Fn(usize) -> bool,
    ) -> bool {
        if *self.kbm_off {
            return false;
        }
        self.profiles.iter().enumerate().any(|(i, p)| {
            !instances.get(i).is_some_and(|inst| inst.is_gone())
                && p.mode != InstanceInputMode::WatchOnly
                && !is_blocked(i)
                && (p.has_pinned_kbm()
                    || (i == focus
                        && (p.keyboard == KbmDeviceBinding::Shared
                            || p.mouse == KbmDeviceBinding::Shared)))
        })
    }

    /// True if any running, unblocked instance on a monitor *other* than `ui_mon` has a
    /// pinned keyboard or pinned mouse.
    pub(super) fn other_monitor_has_unblocked_pinned_kbm(
        &self,
        ui_mon: Option<usize>,
        instances: &[InstanceConn],
        compositor: Option<&CompositorWindow>,
        is_blocked: impl Fn(usize) -> bool,
    ) -> bool {
        // Only Win32's global WH_KEYBOARD_LL/WH_MOUSE_LL hooks swallow WM_INPUT across
        // monitors; Unix X11 capture is already scoped per-monitor via `set_capture_monitor`.
        if !cfg!(windows) {
            return false;
        }
        let Some(c) = compositor else {
            return false;
        };
        if c.monitors().len() <= 1 {
            return false;
        }
        let Some(ui_mon) = ui_mon else { return false };
        self.profiles.iter().enumerate().any(|(i, p)| {
            !instances.get(i).is_some_and(|inst| inst.is_gone())
                && p.mode != InstanceInputMode::WatchOnly
                && !is_blocked(i)
                && c.pane_monitor(i) != ui_mon
                && p.has_pinned_kbm()
        })
    }
}
