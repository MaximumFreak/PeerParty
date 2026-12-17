use peerparty_protocol::ipc::HostMsg;

use super::*;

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

    #[allow(clippy::too_many_arguments)]
    pub(super) fn sync_direct_routing(
        &mut self,
        front: bool,
        focus: usize,
        shell_on: bool,
        shell_mon: usize,
        instances: &mut [InstanceConn],
        compositor: Option<&CompositorWindow>,
        pane_blocked: impl Fn(usize) -> bool,
    ) {
        self.routing.sync_direct_routing(
            front,
            focus,
            shell_on,
            shell_mon,
            instances,
            compositor,
            &mut self.hub,
            pane_blocked,
        );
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
        self.routing.poll_pads(
            focus,
            total_count,
            has_compositor,
            toasts_enabled,
            instances,
            &mut self.hub,
            &mut self.pads,
        )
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
    #[allow(clippy::too_many_arguments)]
    pub(super) fn update_pointer(
        &mut self,
        front: bool,
        focus: usize,
        focus_blocked: bool,
        instances: &[InstanceConn],
        compositor: &mut Option<CompositorWindow>,
        overlay: &OverlayController,
        shell: &ShellState,
    ) {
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
            if desktop::in_front(std::process::id()) && c.pointer_into(f) {
                instances[f].send(&HostMsg::Note {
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
                None => (
                    instances[f].cursor_locked,
                    false,
                    instances[f].cursor_hidden,
                    instances[f].cursor_shape == Some(0),
                    instances[f].cursor_shape,
                    0,
                    None,
                ),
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
        let pointer_changed = c.update_pointer(
            f,
            lock.then_some(f),
            clip_norm,
            overlay_owns_mask,
            game_hide,
            idle_hide,
            shape.unwrap_or(0),
            shape_gen,
            cursor_bmp,
        );
        c.set_shell_cursor_on(
            shell_mon,
            (hw_shell_cursor && shell_ptr_visible).then(|| shell.ui.cursor_icon()),
        );
        if pointer_changed {
            let text = if lock {
                if game_hide {
                    "session: the game locked its cursor: the mouse stays in its pane, the pointer hidden, while the session is in front".to_string()
                } else {
                    "session: the game confined its cursor: the mouse stays in its pane while the session is in front".to_string()
                }
            } else {
                "session: the mouse is free of the pane again (the cursor unlocked, the overlay opened, or the session left the front)".to_string()
            };
            instances[f].send(&HostMsg::Note { text });
        }
        if let Some((hidden, still)) = c.take_pointer_change() {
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
            instances[f].send(&HostMsg::Note { text });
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
        self.profiles.set(profiles);
        let any_multi = self.profiles.iter().any(|p| p.pads.len() > 1);
        let mut seat_map: Vec<Vec<usize>> = Vec::with_capacity(total);
        let mut pins: Vec<Option<pad::DevicePin>> = Vec::new();
        let mut explicit: Vec<bool> = Vec::new();
        if !any_multi {
            for prof in self.profiles.iter() {
                let idx = pins.len();
                match prof.pads.first().copied() {
                    Some(PadPortBinding::Auto) => {
                        seat_map.push(vec![idx]);
                        pins.push(None);
                        explicit.push(false);
                    }
                    Some(PadPortBinding::AnyPad) => {
                        seat_map.push(vec![idx]);
                        pins.push(None);
                        explicit.push(true);
                    }
                    Some(PadPortBinding::Pinned(pin)) => {
                        seat_map.push(vec![idx]);
                        pins.push(Some(pin));
                        explicit.push(true);
                    }
                    None => {
                        seat_map.push(Vec::new());
                        pins.push(None);
                        explicit.push(false);
                    }
                }
            }
        } else {
            for prof in self.profiles.iter() {
                let mut ports = Vec::with_capacity(prof.pads.len());
                for binding in prof
                    .pads
                    .iter()
                    .take(peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE)
                {
                    let flat = pins.len();
                    ports.push(flat);
                    match *binding {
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
                }
                seat_map.push(ports);
            }
        }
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
                if new_flat < new_len
                    && let Some(&b) = pads.per.get(old_flat)
                {
                    new_per[new_flat] = b;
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

    /// Pushes updated pinned KB/M targets and the active shared-mouse target to the
    /// dedicated high-priority Raw Input thread whenever assignments, focus, target HWNDs,
    /// client sizes, or pause state change.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sync_direct_routing(
        &mut self,
        front: bool,
        focus: usize,
        shell_on: bool,
        shell_mon: usize,
        instances: &mut [InstanceConn],
        compositor: Option<&CompositorWindow>,
        input: &mut InputHub,
        is_blocked: impl Fn(usize) -> bool,
    ) {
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
            let prof = &self.profiles[i];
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
                        compositor, i, block, hwnd, cw, ch, pinned_vc, active,
                    ),
                );
                true
            } else if shared_mouse_idx == Some(i) {
                routing.shared_mouse = Some(platform::make_direct_mouse_target(
                    compositor,
                    i,
                    block,
                    hwnd,
                    cw,
                    ch,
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
            let what = match &self.inputs[k] {
                SlotInput::Auto => "a controller (the first one used that no other player has), and the keyboard and mouse while their pane has the focus".to_string(),
                SlotInput::KeyboardMouse => "the keyboard and mouse, never a controller".to_string(),
                SlotInput::Controller if has_kbm => "a controller (clicking their pane won't pull the keyboard and mouse onto it; Ctrl+Alt+1-9 still can)".to_string(),
                SlotInput::Controller => "a controller; the keyboard and mouse only while their pane has the focus".to_string(),
                SlotInput::Device(pin) if has_kbm => format!("pinned device {} (clicking their pane won't pull the keyboard and mouse onto it; Ctrl+Alt+1-9 still can)", pin.to_token()),
                SlotInput::Device(pin) => format!("pinned device {}; the keyboard and mouse only while their pane has the focus", pin.to_token()),
                SlotInput::Custom(p) => format!("custom profile {}", p.to_token()),
            };
            inst.send(&HostMsg::Note {
                text: format!("input: player {} plays with {what}", k + 1),
            });
        }
        if let Some(k) = self
            .profiles
            .iter()
            .position(InstanceInputs::wants_shared_kbm_focus)
            && k < instances.len()
        {
            instances[k].send(&HostMsg::Note {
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
        next_inputs[k] = profile.into_slot_input();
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
                peerparty_launcher_input::stage::assign_device_to_instance(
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
                if matches!(
                    device,
                    peerparty_launcher_input::stage::StageDevice::Keyboard { .. }
                        | peerparty_launcher_input::stage::StageDevice::Mouse { .. }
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
                peerparty_launcher_input::stage::unassign_device_from_instance(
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

    /// Whether a mouse click on pane `i` may switch keyboard-and-mouse focus to it.
    /// When a player explicitly chose keyboard and mouse, clicking an explicit
    /// controller player's pane won't steal focus onto it (Ctrl+Alt+1-9 still can).
    pub(super) fn click_can_focus(&self, i: usize) -> bool {
        let has_kbm = self
            .profiles
            .iter()
            .any(InstanceInputs::wants_shared_kbm_focus);
        !(has_kbm && self.inputs.get(i).is_some_and(SlotInput::is_controller))
    }

    /// Whether each flattened controller seat may take a controller now (`Pads::set_open`);
    /// None for a copy alone. Includes planned seats waiting on staggered launch so boot
    /// pre-seating works while copy 0 is starting up.
    pub(super) fn seat_open(
        &self,
        stagger_total: usize,
        instances: &[InstanceConn],
        has_compositor: bool,
    ) -> Option<Vec<pad::Open>> {
        let total = stagger_total.max(instances.len());
        if !has_compositor || total <= 1 {
            return None;
        }
        let flat_count = self
            .seat_map
            .iter()
            .flat_map(|v| v.iter().copied())
            .max()
            .map_or(0, |m| m + 1)
            .max(total);
        let mut open = vec![pad::Open::No; flat_count];
        for (k, ports) in self.seat_map.iter().enumerate() {
            if instances.get(k).is_some_and(|i| i.is_gone()) {
                continue;
            }
            let Some(prof) = self.profiles.get(k) else {
                continue;
            };
            if prof.mode == InstanceInputMode::WatchOnly {
                continue;
            }
            for (port_idx, &flat) in ports.iter().enumerate() {
                let state = match prof.pads.get(port_idx).copied() {
                    Some(PadPortBinding::Auto) if self.kbm_player.get(k) == Some(&true) => {
                        pad::Open::Later
                    }
                    Some(
                        PadPortBinding::Auto | PadPortBinding::AnyPad | PadPortBinding::Pinned(_),
                    ) => pad::Open::Yes,
                    None => pad::Open::No,
                };
                if flat < open.len() {
                    open[flat] = state;
                }
            }
        }
        Some(open)
    }

    /// Maps a flattened `Pads` seat index back to `(instance_idx, pad_port_idx)`.
    pub(super) fn instance_for_flat_seat(&self, flat: usize) -> Option<(usize, usize)> {
        for (inst, ports) in self.seat_map.iter().enumerate() {
            if let Some(port) = ports.iter().position(|&s| s == flat) {
                return Some((inst, port));
            }
        }
        None
    }

    /// Reads the controllers once for the tick, returning view-invalidation and newly
    /// seated controller toast payloads for the host to dispatch.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn poll_pads(
        &mut self,
        focus: usize,
        stagger_total: usize,
        has_compositor: bool,
        toasts_enabled: bool,
        instances: &[InstanceConn],
        input: &mut InputHub,
        pads_out: &mut PadFrame,
    ) -> PollPadsOutcome {
        let open = self.seat_open(stagger_total, instances, has_compositor);
        let dev_changed = input.take_device_changed();
        let pads = input.pads();
        if dev_changed {
            pads.wake_xinput();
        }
        if let Some(open) = open {
            pads.set_open(open);
        }
        let all = pads.poll();
        let seated = std::mem::take(&mut pads.newly_seated);
        let confirmed = std::mem::take(&mut pads.newly_confirmed);
        let notes = std::mem::take(&mut pads.notes);
        *pads_out = PadFrame {
            all,
            per: pads.per.clone(),
            spare: pads.spare,
            homes: std::mem::take(&mut pads.homes),
        };
        let view_changed = dev_changed || !seated.is_empty() || !confirmed.is_empty();
        if dev_changed {
            self.kbm_devices_at = None;
        }
        let session = has_compositor && stagger_total.max(instances.len()) > 1;
        let mut seat_toasts = Vec::new();
        for (seat, name) in seated.into_iter().chain(confirmed) {
            let (inst_idx, port_idx) = self.instance_for_flat_seat(seat).unwrap_or((seat, 0));
            let to = if inst_idx < instances.len() {
                inst_idx
            } else {
                focus
            };
            // Its player is told which controller is theirs now, with more than one
            // player (one playing alone needn't be).
            let product = session.then(|| input.pads().product_name(seat)).flatten();
            let named = product
                .as_ref()
                .map(|p| format!(", {p:?}"))
                .unwrap_or_default();
            let port_suffix = if self.seat_map.get(inst_idx).is_some_and(|p| p.len() > 1) {
                format!(" port {}", port_idx + 1)
            } else {
                String::new()
            };
            let text = format!(
                "input: {name}{named} claimed seat {seat} (player {}{port_suffix})",
                inst_idx + 1
            );
            if instances[to].first_state {
                peerparty_launcher_rt::logging::note(instances[to].pid, &text);
            } else {
                instances[to].send(&HostMsg::Note { text });
            }
            // Why a player who'd used the keyboard got a controller anyway.
            if session && port_idx == 0 && self.kbm_player.get(inst_idx) == Some(&false) {
                let (keys, all) = if self.kbm_seen.pane == inst_idx {
                    (self.kbm_seen.key_count, self.kbm_seen.count)
                } else {
                    (0, 0)
                };
                let text = format!(
                    "input: player {} wasn't the keyboard player yet ({keys} keys, {all} presses counted in their pane; {KBM_PLAYER_KEY_PRESSES} key or {KBM_PLAYER_PRESSES} presses make one, and presses into a startup dialog, the overlay or another window don't count)",
                    inst_idx + 1
                );
                if instances[to].first_state {
                    peerparty_launcher_rt::logging::note(instances[to].pid, &text);
                } else {
                    instances[to].send(&HostMsg::Note { text });
                }
            }
            if let Some(p) = product
                && toasts_enabled
            {
                seat_toasts.push((inst_idx, p));
            }
        }
        let cur = &instances[focus];
        for text in notes {
            if cur.first_state {
                peerparty_launcher_rt::logging::note(cur.pid, &text);
            } else {
                cur.send(&HostMsg::Note { text });
            }
        }
        PollPadsOutcome {
            view_changed,
            seat_toasts,
        }
    }

    /// A split-screen session: a player with no controller yet who presses keys and
    /// mouse buttons in their pane (while it has the focus) plays with the keyboard and
    /// mouse, so a controller used next goes to another player first (`seat_open`).
    /// Clicks or keypresses aimed at a Win32 startup dialog (e.g. safe-mode / optimal
    /// settings prompts) are ignored so dismissing a prompt never claims keyboard play.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn watch_keyboard(
        &mut self,
        front: bool,
        focus: usize,
        focus_blocked: bool,
        instances: &[InstanceConn],
        compositor: Option<&CompositorWindow>,
        input: &mut InputHub,
    ) {
        if compositor.is_none() || instances.len() <= 1 {
            return;
        }
        let presses = input.kbm_presses();
        let new = presses.saturating_sub(self.kbm_seen.last);
        self.kbm_seen.last = presses;
        let key_presses = input.kbm_key_presses();
        let new_keys = key_presses.saturating_sub(self.kbm_seen.last_keys);
        self.kbm_seen.last_keys = key_presses;
        let f = focus;
        // Early-out before Win32 foreground/class queries on quiet 60 Hz ticks.
        if (new == 0 && new_keys == 0)
            || !front
            || *self.kbm_off
            || focus_blocked
            || self.kbm_player.get(f) != Some(&false)
            || self.inputs.get(f) != Some(&SlotInput::Auto)
        {
            return;
        }
        let fg = desktop::foreground();
        let comp_front =
            compositor.is_none_or(|c| c.hwnd() == 0 || desktop::in_front(std::process::id()));
        if fg.dialog || !comp_front {
            return;
        }
        if self.kbm_seen.pane != f {
            self.kbm_seen.pane = f;
            self.kbm_seen.count = 0;
            self.kbm_seen.key_count = 0;
        }
        let info = input.pads().seat_info();
        let has_confirmed_pad = self.seat_map.get(f).is_some_and(|ports| {
            ports
                .iter()
                .any(|&s| info.get(s).is_some_and(Option::is_some) && !input.pads().is_tentative(s))
        });
        if has_confirmed_pad {
            return;
        }
        self.kbm_seen.count += new;
        self.kbm_seen.key_count += new_keys;
        if self.kbm_seen.key_count >= KBM_PLAYER_KEY_PRESSES
            || self.kbm_seen.count >= KBM_PLAYER_PRESSES
        {
            self.kbm_player[f] = true;
            let text = format!(
                "input: player {} plays with the keyboard and mouse ({} keys, {} total presses in their pane, no controller of theirs used yet): a controller used next goes to another player first",
                f + 1,
                self.kbm_seen.key_count,
                self.kbm_seen.count
            );
            instances[f].send(&HostMsg::Note { text });
            let flats: Vec<usize> = self.seat_map.get(f).cloned().unwrap_or_default();
            for flat in flats {
                if let Some((to_flat, pad_name)) = input.pads().migrate_tentative(flat) {
                    let (to_inst, _) = self.instance_for_flat_seat(to_flat).unwrap_or((to_flat, 0));
                    let msg = format!(
                        "input: player {} started on keyboard and mouse; handed untouched controller {pad_name} to player {}",
                        f + 1,
                        to_inst + 1
                    );
                    instances[f].send(&HostMsg::Note { text: msg.clone() });
                    if to_inst != f && to_inst < instances.len() {
                        instances[to_inst].send(&HostMsg::Note { text: msg });
                    }
                }
            }
        }
    }

    /// The players on this PC, for an open overlay's Players page.
    pub(super) fn seats(
        &self,
        me: usize,
        focus: usize,
        instances: &[InstanceConn],
        has_compositor: bool,
        input: &mut InputHub,
    ) -> Option<ui::Seats> {
        if !has_compositor || instances.len() <= 1 {
            return None;
        }
        let info = input.pads().seat_info();
        let n = instances.len();
        let takes_pad = |k: usize| {
            !instances[k].is_gone() && self.seat_map.get(k).is_some_and(|p| !p.is_empty())
        };
        let pad_players = (0..n).filter(|&k| takes_pad(k)).count();
        let players = (0..n)
            .map(|k| {
                let ports = self.seat_map.get(k).map(Vec::as_slice).unwrap_or(&[]);
                let seated_ports: Vec<_> = ports
                    .iter()
                    .filter_map(|&flat| info.get(flat).cloned().flatten())
                    .collect();
                let prof = self.profiles.get(k);
                let detail = if instances[k].is_gone() {
                    peerparty_launcher_rt::t!("overlay.seat_gone").to_string()
                } else if prof.is_some_and(InstanceInputs::has_pinned_kbm) {
                    let mut parts: Vec<String> = Vec::new();
                    if let Some(p) = prof {
                        match p.keyboard {
                            KbmDeviceBinding::Pinned(_) => parts.push("KB".into()),
                            KbmDeviceBinding::Shared => parts.push("Shared KB".into()),
                            KbmDeviceBinding::None => {}
                        }
                        match p.mouse {
                            KbmDeviceBinding::Pinned(_) => parts.push("Mouse".into()),
                            KbmDeviceBinding::Shared => parts.push("Shared Mouse".into()),
                            KbmDeviceBinding::None => {}
                        }
                    }
                    if !seated_ports.is_empty() {
                        parts.push(format!(
                            "{} pad{}",
                            seated_ports.len(),
                            if seated_ports.len() == 1 { "" } else { "s" }
                        ));
                    }
                    if parts.is_empty() {
                        peerparty_launcher_rt::t!("overlay.seat_kbm").to_string()
                    } else {
                        parts.join(" + ")
                    }
                } else if ports.is_empty() {
                    peerparty_launcher_rt::t!("overlay.seat_kbm").to_string()
                } else if ports.len() > 1 {
                    if seated_ports.is_empty() {
                        format!("{} pad ports (waiting)", ports.len())
                    } else {
                        let kinds: Vec<_> =
                            seated_ports.iter().map(|s| style_word(s.style)).collect();
                        format!(
                            "{} / {} pads ({})",
                            seated_ports.len(),
                            ports.len(),
                            kinds.join(", ")
                        )
                    }
                } else {
                    match seated_ports.first() {
                        Some(s) if s.here => {
                            peerparty_launcher_rt::t!(
                                "overlay.seat_pad",
                                kind = style_word(s.style)
                            )
                        }
                        Some(s) => peerparty_launcher_rt::t!(
                            "overlay.seat_away",
                            kind = style_word(s.style)
                        ),
                        None if self.kbm_player.get(k) == Some(&true) => {
                            peerparty_launcher_rt::t!("overlay.seat_later").to_string()
                        }
                        None => peerparty_launcher_rt::t!("overlay.seat_none").to_string(),
                    }
                };
                let can_add_pad = !instances[k].is_gone()
                    && ports.len() < peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE;
                ui::PlayerSeat {
                    detail,
                    can_swap: takes_pad(k) && pad_players > 1,
                    can_free: takes_pad(k) && !seated_ports.is_empty(),
                    can_add_pad,
                }
            })
            .collect();
        Some(ui::Seats {
            players,
            me,
            keyboard: (!*self.kbm_off).then_some(focus),
        })
    }

    /// Player `k`'s primary controller trades places with the next player's who plays with one.
    /// Returns `[k, other]` when a swap occurred so callers can reset pad nav state.
    pub(super) fn swap_seat(
        &self,
        k: usize,
        asked_by: usize,
        instances: &[InstanceConn],
        input: &mut InputHub,
        pads: &mut PadFrame,
    ) -> Option<[usize; 2]> {
        let n = instances.len();
        let takes_pad = |j: usize| {
            !instances[j].is_gone() && self.seat_map.get(j).is_some_and(|p| !p.is_empty())
        };
        let other = (1..n).map(|d| (k + d) % n).find(|&j| takes_pad(j))?;
        let &flat_a = self.seat_map.get(k).and_then(|p| p.first())?;
        let &flat_b = self.seat_map.get(other).and_then(|p| p.first())?;
        input.pads().swap(flat_a, flat_b);
        let need = flat_a.max(flat_b) + 1;
        if pads.per.len() < need {
            pads.per.resize(need, 0);
        }
        pads.per.swap(flat_a, flat_b);
        let text = format!(
            "input: player {} and player {} traded controllers (asked from player {}'s overlay)",
            k + 1,
            other + 1,
            asked_by + 1
        );
        for j in [k, other] {
            instances[j].send(&HostMsg::Note { text: text.clone() });
        }
        Some([k, other])
    }

    /// Player `k`'s controller(s) are let go: the next controller used takes their seat.
    pub(super) fn free_seat(
        &self,
        k: usize,
        asked_by: usize,
        instances: &[InstanceConn],
        input: &mut InputHub,
    ) {
        let flats: Vec<usize> = self.seat_map.get(k).cloned().unwrap_or_default();
        for flat in flats {
            input.pads().free(flat);
        }
        let text = format!(
            "input: player {}'s controller let go (asked from player {}'s overlay): the next controller used takes their seat",
            k + 1,
            asked_by + 1
        );
        instances[k].send(&HostMsg::Note { text });
    }

    /// The keyboard and mouse go `d` steps on (wrapping through active players and Off).
    /// Returns `Some(target)` when focus should move to player `target`.
    pub(super) fn keyboard_step(
        &mut self,
        d: i32,
        focus: usize,
        instances: &[InstanceConn],
    ) -> Option<usize> {
        let mut opts: Vec<Option<usize>> = (0..instances.len())
            .filter(|&j| !instances[j].is_gone())
            .map(Some)
            .collect();
        opts.push(None);
        let cur = if *self.kbm_off { None } else { Some(focus) };
        let at = opts.iter().position(|&o| o == cur).unwrap_or(0) as i32;
        match opts[(at + d).rem_euclid(opts.len() as i32) as usize] {
            Some(j) => {
                self.kbm_off.set(false);
                let text = format!(
                    "input: the keyboard and mouse go to player {} (from the overlay)",
                    j + 1
                );
                instances[j].send(&HostMsg::Note { text });
                Some(j)
            }
            None => {
                self.kbm_off.set(true);
                instances[focus].send(&HostMsg::Note {
                    text: "input: keyboard and mouse to games turned off (controllers only, from the overlay)".into(),
                });
                None
            }
        }
    }

    /// Copy `i`'s player's controller(s) this tick: a copy alone reads every controller; a
    /// session's copy reads the controller(s) mapped to its ports, and the focused copy
    /// also reads any unseated spare controllers.
    pub(super) fn pane_pad(
        &self,
        i: usize,
        focus: usize,
        instances: &[InstanceConn],
        compositor: Option<&CompositorWindow>,
        pads: &PadFrame,
    ) -> u32 {
        if compositor.is_none() || instances.len() <= 1 {
            return pads.all;
        }
        let own = if let Some(ports) = self.seat_map.get(i) {
            ports.iter().fold(0u32, |acc, &flat| {
                acc | pads.per.get(flat).copied().unwrap_or(0)
            })
        } else {
            match instances.get(i).map(|c| &c.spec.input_assignment) {
                Some(InputAssignment::Controller { index }) => usize::try_from(*index)
                    .ok()
                    .and_then(|k| pads.per.get(k))
                    .copied()
                    .unwrap_or(0),
                _ => 0,
            }
        };
        let spare = if i == focus {
            pads.per
                .iter()
                .enumerate()
                .filter(|(k, _)| {
                    self.instance_for_flat_seat(*k).is_none()
                        && Self::instance_for_pad(instances, *k).is_none()
                })
                .fold(pads.spare, |a, (_, b)| a | b)
        } else {
            0
        };
        own | spare
    }

    /// Whose overlay a Home press on the controller of flat seat `k` (None: one without a
    /// seat) is for: the copy that seat was given, else the focused one.
    pub(super) fn pane_for_pad(
        &self,
        k: Option<usize>,
        focus: usize,
        instances: &[InstanceConn],
        compositor: Option<&CompositorWindow>,
    ) -> usize {
        if compositor.is_none() {
            return focus;
        }
        k.and_then(|k| {
            self.instance_for_flat_seat(k)
                .map(|(inst, _)| inst)
                .or_else(|| Self::instance_for_pad(instances, k))
        })
        .unwrap_or(focus)
    }

    /// Flat controller seats belonging to running panes hosted on `target_mon`.
    pub(super) fn seats_on_monitor(
        &self,
        target_mon: usize,
        instances: &[InstanceConn],
        compositor: Option<&CompositorWindow>,
    ) -> Vec<usize> {
        let mut seats = Vec::new();
        for (i, inst) in instances.iter().enumerate() {
            if inst.is_gone() {
                continue;
            }
            let on_mon = compositor.is_none_or(|c| c.pane_monitor(i) == target_mon);
            if !on_mon {
                continue;
            }
            if let Some(ports) = self.seat_map.get(i) {
                seats.extend_from_slice(ports);
            } else if let InputAssignment::Controller { index } = inst.spec.input_assignment
                && let Ok(k) = usize::try_from(index)
            {
                seats.push(k);
            }
        }
        seats
    }
}
