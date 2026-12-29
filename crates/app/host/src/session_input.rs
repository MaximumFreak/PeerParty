use peerparty_protocol::ipc::HostMsg;

use super::*;
use peerparty_display::desktop;
use peerparty_input::{input_hub, pad};
use peerparty_overlay as ui;
use peerparty_shell_ui as shell_ui;

/// Typed outcome returned by `InputRoutingState::poll_pads`.
pub(super) struct PollPadsOutcome {
    pub view_changed: bool,
    pub seat_toasts: Vec<(usize, String)>,
}

/// Typed outcome returned by `InputRoutingState::apply_shell_action`.
#[derive(Default)]
pub(super) struct InputShellActionOutcome {
    pub sync_direct: bool,
    pub update_capture: bool,
    pub toast_other_monitors: Option<(&'static str, &'static str)>,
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
        self.routing
            .poll_pads(super::session_input_seats::PollPadsArgs {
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

    /// Keeps the real mouse in the focused pane while its game has locked its cursor (an
    /// aiming game), and hides the pointer while locked, while the focused overlay or
    /// Layout Studio owns the cursor (`WH_MOUSE_LL` anchors the system cursor while the
    /// overlay draws its own), while the game hid its cursor (`ShowCursor`), or while the
    /// mouse sits idle with controllers active (or KBM off).
    pub(super) fn update_pointer(&mut self, args: PointerUpdateArgs<'_>) {
        let PointerUpdateArgs {
            front,
            focus,
            focus_blocked,
            instances,
            compositor,
            overlay,
            shell,
        } = args;
        let f = focus;
        // The mouse went to another player: a pointer left over another pane would hold
        // the game's cursor at its pane's edge until it crossed over. Not while an overlay
        // or Layout Studio is open (the pointer is working it): once it closes.
        if self.pointer_to_focus && (*self.kbm_off || instances.get(f).is_none_or(|i| i.is_gone()))
        {
            self.pointer_to_focus = false;
        }
        if self.pointer_to_focus
            && front
            && !focus_blocked
            && let Some(c) = compositor.as_ref()
        {
            self.pointer_to_focus = false;
            if desktop::in_front(std::process::id())
                && c.pointer_into(f)
                && let Some(inst) = instances.get(f)
            {
                inst.send(&HostMsg::Note {
                    text: "session: the mouse was over another pane: the pointer moved to the middle of this one, whose player has it now".into(),
                });
            }
        }
        // Only idle-hide the pointer when KBM is off OR the *focused* pane itself is
        // driven by a controller (never hide a KB/M player's cursor just because another
        // pane in the session uses a controller).
        let focused_has_pad = instances
            .get(f)
            .is_some_and(|i| i.input.as_ref().is_some_and(|b| b.pad_connected()));
        let fb = instances
            .get(f)
            .and_then(|i| i.input.as_ref())
            .and_then(|b| b.cursor_channel())
            .and_then(|ch| ch.read_feedback());
        let cursor_bmp = instances
            .get(f)
            .and_then(|i| i.input.as_ref())
            .and_then(|b| b.cursor_bitmap());
        let multi_mouse = self.multi_mouse_active(f, instances);
        let shell_visible = shell.ui.is_visible();
        let shell_on = shell.is_active();
        let shell_mon = shell.monitor.unwrap_or(0);
        let (ours, hw_shell_cursor, shell_mon_bounds) = {
            let Some(c) = compositor.as_ref() else {
                return;
            };
            let ours = front && c.hwnd() != 0 && desktop::in_front(std::process::id());
            let hw_shell_cursor = cfg!(windows)
                && ours
                && shell_visible
                && !overlay.under_gamebar
                && c.supports_gpu_overlay(shell_mon);
            let shell_mon_bounds = hw_shell_cursor.then(|| {
                let b = c
                    .monitors()
                    .get(shell_mon)
                    .copied()
                    .unwrap_or_else(|| c.bounds());
                (
                    b.x,
                    b.y,
                    b.x.saturating_add(b.width as i32),
                    b.y.saturating_add(b.height as i32),
                )
            });
            (ours, hw_shell_cursor, shell_mon_bounds)
        };
        input::set_hardware_cursor(hw_shell_cursor, shell_mon_bounds);
        let shell_ptr_visible = shell.ui.pointer_visible();
        let studio_on = shell.studio.active;
        let overlay_owns_mask =
            overlay.overlay_owns_mask(shell, compositor.as_ref(), ours, hw_shell_cursor);
        let Some(c) = compositor.as_mut() else {
            return;
        };
        let active = ours && !focus_blocked && instances.get(f).is_some_and(|i| !i.is_gone());
        let (clipped, recentering, hidden_show, hidden_shape, shape, shape_gen, clip_norm) =
            match fb {
                Some((fb, sgen)) => (
                    fb.clipped(),
                    fb.recentering(),
                    fb.hidden_show(),
                    fb.hidden_shape(),
                    fb.has_shape().then_some(fb.handle),
                    sgen,
                    fb.clip_norm(),
                ),
                None => {
                    let Some(inst) = instances.get(f) else {
                        return;
                    };
                    (
                        inst.cursor_locked,
                        false,
                        inst.cursor_hidden,
                        inst.cursor_shape == Some(0),
                        inst.cursor_shape,
                        0,
                        None,
                    )
                }
            };
        // Never confine the OS pointer to a game pane on another monitor while ShellUi
        // or Layout Studio is open, so the cursor remains free to reach the overlay.
        let lock = active
            && !shell_on
            && !studio_on
            && !*self.kbm_off
            && !multi_mouse
            && (clipped || recentering);
        let shape = if active && !*self.kbm_off && !multi_mouse {
            shape
        } else {
            None
        };
        let game_hide = active
            && (multi_mouse || (!*self.kbm_off && (hidden_show || hidden_shape || recentering)));
        let idle_hide = active && (*self.kbm_off || focused_has_pad);
        let pointer_changed = c.update_pointer(crate::compositor::PointerUpdate {
            focus: f,
            confine: lock.then_some(f),
            clip_norm,
            overlay_owns_mask,
            game_hide,
            idle_hide,
            shape: shape.unwrap_or(0),
            shape_gen,
            cursor_bmp,
        });
        c.set_shell_cursor_on(
            shell_mon,
            (hw_shell_cursor && shell_ptr_visible).then(|| shell.ui.cursor_icon()),
        );
        if pointer_changed && let Some(inst) = instances.get(f) {
            let text = if lock {
                if game_hide {
                    "session: the game locked its cursor: the mouse stays in its pane, the pointer hidden, while the session is in front".to_string()
                } else {
                    "session: the game confined its cursor: the mouse stays in its pane while the session is in front".to_string()
                }
            } else {
                "session: the mouse is free of the pane again (the cursor unlocked, the overlay opened, or the session left the front)".to_string()
            };
            inst.send(&HostMsg::Note { text });
        }
        if let Some((hidden, still)) = c.take_pointer_change()
            && let Some(inst) = instances.get(f)
        {
            let text = if hidden {
                format!(
                    "session: the pointer hides: the mouse sat still while {} ({still} mouse moves that didn't move it left out)",
                    if *self.kbm_off {
                        "keyboard and mouse are off"
                    } else {
                        "controllers play"
                    }
                )
            } else {
                format!(
                    "session: the pointer shows: the mouse moved ({still} mouse moves that didn't move it left out)"
                )
            };
            inst.send(&HostMsg::Note { text });
        }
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

pub(super) struct DirectRoutingArgs<'a> {
    pub(super) front: bool,
    pub(super) focus: usize,
    pub(super) shell_on: bool,
    pub(super) shell_mon: usize,
    pub(super) instances: &'a mut [InstanceConn],
    pub(super) compositor: Option<&'a CompositorWindow>,
}

pub(super) struct PointerUpdateArgs<'a> {
    pub(super) front: bool,
    pub(super) focus: usize,
    pub(super) focus_blocked: bool,
    pub(super) instances: &'a [InstanceConn],
    pub(super) compositor: &'a mut Option<CompositorWindow>,
    pub(super) overlay: &'a OverlayController,
    pub(super) shell: &'a ShellState,
}

impl InputRoutingState {
    /// Pushes updated pinned KB/M targets and the active shared-mouse target to the
    /// dedicated high-priority Raw Input thread whenever assignments, focus, target HWNDs,
    /// client sizes, or pause state change.
    pub(super) fn sync_direct_routing(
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
            let hwnd = compositor.and_then(|c| c.source_hwnd(i)).unwrap_or(0);
            let wake_raw = platform::gpu_wake_raw(compositor, i);
            let (cw, ch) = instances
                .get(i)
                .and_then(|inst| inst.screen_size())
                .unwrap_or((1280, 720));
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
            if let KbmDeviceBinding::Pinned(m) = prof.mouse {
                any_routing = true;
                let other_mon = compositor.is_some_and(|c| c.pane_monitor(i) != shell_mon);
                let pinned_vc = multi_mouse || (shell_on && active && other_mon);
                let h = m.rotate_left(5)
                    ^ ((i as u64).rotate_left(31))
                    ^ ((hwnd as u64).rotate_left(19))
                    ^ ((wake_raw as u64).rotate_left(7))
                    ^ (u64::from(cw) << 16)
                    ^ u64::from(ch)
                    ^ (u64::from(active) << 4)
                    ^ (u64::from(pinned_vc) << 6);
                sig = sig.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(h ^ 2);
            } else if has_session && i == focus && prof.mouse == KbmDeviceBinding::Shared {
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
        if !any_routing && !self.direct_active {
            return;
        }
        if any_routing && self.direct_active && sig == self.direct_sig {
            return;
        }
        self.direct_sig = if any_routing { sig } else { 0 };
        self.direct_active = any_routing;
        let mut routing = input_hub::DirectRouting {
            paused,
            ..Default::default()
        };
        for i in 0..self.profiles.len() {
            let blocked = is_blocked(i);
            let other_mon = compositor.is_some_and(|c| c.pane_monitor(i) != shell_mon);
            let hwnd = compositor.and_then(|c| c.source_hwnd(i)).unwrap_or(0);
            let Some(inst) = instances.get_mut(i) else {
                continue;
            };
            let (cw, ch) = inst.screen_size().unwrap_or((1280, 720));
            let gone = inst.is_gone();
            let Some(block) = inst.input.as_mut() else {
                continue;
            };
            let Some(prof) = self.profiles.get(i) else {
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
                let pinned_vc = multi_mouse || (shell_on && active && other_mon);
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
            } else if shared_mouse_idx == Some(i) {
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
        input.set_direct_routing(routing);
    }

    /// What each player plays with, for a session just started: each one's said in
    /// their game's log, returning the pane index that should receive initial KB/M focus.
    pub(super) fn set_inputs(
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
    pub(super) fn apply_live_profile(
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
    pub(super) fn apply_shell_action(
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
            ShellAction::AssignInputDevice { target, device } => {
                let total = stagger_total.max(instances.len()).max(target + 1);
                let mut profiles: Vec<InstanceInputs> =
                    self.inputs.iter().map(SlotInput::to_profile).collect();
                profiles.resize_with(total, InstanceInputs::auto);
                peerparty_input::stage::assign_device_to_instance(&mut profiles, target, &device);
                self.inputs.set(
                    profiles
                        .into_iter()
                        .map(InstanceInputs::into_slot_input)
                        .collect(),
                );
                if matches!(
                    device,
                    peerparty_input::stage::StageDevice::Keyboard { .. }
                        | peerparty_input::stage::StageDevice::Mouse { .. }
                ) {
                    self.kbm_off.set(false);
                }
                self.rebuild_seat_map(stagger_total, instances.len(), input, pads);
                out.sync_direct = true;
                out.update_capture = true;
                let (_, label) = device.name_entry();
                cur.send(&HostMsg::Note {
                    text: format!("input: assigned {label} to player {}", target + 1),
                });
            }
            ShellAction::UnassignInputDevice { target, device } => {
                let total = stagger_total.max(instances.len());
                let mut profiles: Vec<InstanceInputs> =
                    self.inputs.iter().map(SlotInput::to_profile).collect();
                profiles.resize_with(total, InstanceInputs::auto);
                peerparty_input::stage::unassign_device_from_instance(
                    &mut profiles,
                    target,
                    &device,
                );
                self.inputs.set(
                    profiles
                        .into_iter()
                        .map(InstanceInputs::into_slot_input)
                        .collect(),
                );
                self.rebuild_seat_map(stagger_total, instances.len(), input, pads);
                out.sync_direct = true;
                out.update_capture = true;
                let (_, label) = device.name_entry();
                cur.send(&HostMsg::Note {
                    text: format!("input: unassigned {label} from player {}", target + 1),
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
