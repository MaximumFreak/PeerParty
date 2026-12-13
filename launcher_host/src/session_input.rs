use std::time::Instant;

use peerparty_protocol::ipc::HostMsg;

use super::*;

impl SessionHost {
    /// Which running split-screen copy owns controller `pad_index` (if any).
    pub(super) fn instance_for_pad(&self, pad_index: usize) -> Option<usize> {
        let want = u32::try_from(pad_index).ok()?;
        self.instances.iter().position(|inst| {
            !inst.is_gone() && matches!(inst.spec.input_assignment, InputAssignment::Controller { index } if index == want)
        })
    }

    /// Bitmask of monitors whose native OS cursor should be hidden because an overlay
    /// (`ShellUi`, standalone `LayoutStudio`, or a pane's Compact Overlay) renders its
    /// own cursor on that monitor.
    pub(super) fn overlay_owns_mask(&self, ours: bool, hw_shell_cursor: bool) -> u64 {
        if !ours || self.overlay.any_system_overlay() {
            return 0;
        }
        let Some(c) = self.compositor.as_ref() else {
            return 0;
        };
        let mon_count = c.monitors().len();
        let shell_visible = self.shell.ui.is_visible();
        let shell_mon = self.shell.monitor.unwrap_or(0);
        let mut mask = 0u64;
        if shell_visible && (!hw_shell_cursor || !self.shell.ui.pointer_visible()) && shell_mon < 64
        {
            mask |= 1u64 << shell_mon;
        }
        if self.layout_studio.active {
            let sm = self
                .layout_studio
                .active_monitor
                .min(mon_count.saturating_sub(1));
            if sm < 64 {
                mask |= 1u64 << sm;
            }
        }
        for (i, pane) in self.overlay.panes.iter().enumerate() {
            if pane.visible {
                let pm = c.pane_monitor(i);
                if (!shell_visible || pm != shell_mon) && pm < 64 {
                    mask |= 1u64 << pm;
                }
            }
        }
        mask
    }

    /// Keeps the real mouse in the focused pane while its game has locked its cursor (an
    /// aiming game), and hides the pointer while locked, while the focused overlay or
    /// Layout Studio owns the cursor (`WH_MOUSE_LL` anchors the system cursor while the
    /// overlay draws its own), while the game hid its cursor (`ShowCursor`), or while the
    /// mouse sits idle with controllers active (or KBM off).
    pub(super) fn update_pointer(&mut self, front: bool) {
        let f = *self.focus;
        // The mouse went to another player: a pointer left over another pane would hold
        // the game's cursor at its pane's edge until it crossed over. Not while an overlay
        // or Layout Studio is open (the pointer is working it): once it closes.
        if self.routing.pointer_to_focus
            && (*self.routing.kbm_off || self.instances.get(f).is_none_or(|i| i.is_gone()))
        {
            self.routing.pointer_to_focus = false;
        }
        if self.routing.pointer_to_focus
            && front
            && !self.pane_blocked_by_ui(f)
            && let Some(c) = self.compositor.as_ref()
        {
            self.routing.pointer_to_focus = false;
            if desktop::in_front(std::process::id()) && c.pointer_into(f) {
                self.instances[f].send(&HostMsg::Note { text: "session: the mouse was over another pane: the pointer moved to the middle of this one, whose player has it now".into() });
            }
        }
        // Only idle-hide the pointer when KBM is off OR the *focused* pane itself is
        // driven by a controller (never hide a KB/M player's cursor just because another
        // pane in the session uses a controller).
        let focused_has_pad = self
            .instances
            .get(f)
            .is_some_and(|i| i.input.as_ref().is_some_and(|b| b.pad_connected()));
        let fb = self
            .instances
            .get(f)
            .and_then(|i| i.input.as_ref())
            .and_then(|b| b.cursor_channel())
            .and_then(|ch| ch.read_feedback());
        let cursor_bmp = self
            .instances
            .get(f)
            .and_then(|i| i.input.as_ref())
            .and_then(|b| b.cursor_bitmap());
        let multi_mouse = self.multi_mouse_active();
        let shell_visible = self.shell.ui.is_visible();
        let shell_on = self.shell_active();
        let shell_mon = self.shell.monitor.unwrap_or(0);
        let focus_blocked = self.pane_blocked_by_ui(f);
        let (ours, hw_shell_cursor, shell_mon_bounds) = {
            let Some(c) = self.compositor.as_ref() else {
                return;
            };
            let ours = front && c.hwnd() != 0 && desktop::in_front(std::process::id());
            let hw_shell_cursor = cfg!(windows)
                && ours
                && shell_visible
                && !self.overlay.under_gamebar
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
        let shell_ptr_visible = self.shell.ui.pointer_visible();
        let studio_on = self.layout_studio.active;
        let overlay_owns_mask = self.overlay_owns_mask(ours, hw_shell_cursor);
        let Some(c) = self.compositor.as_mut() else {
            return;
        };
        let active = ours && !focus_blocked && self.instances.get(f).is_some_and(|i| !i.is_gone());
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
                    self.instances[f].cursor_locked,
                    false,
                    self.instances[f].cursor_hidden,
                    self.instances[f].cursor_shape == Some(0),
                    self.instances[f].cursor_shape,
                    0,
                    None,
                ),
            };
        // Never confine the OS pointer to a game pane on another monitor while ShellUi
        // or Layout Studio is open, so the cursor remains free to reach the overlay.
        let lock = active
            && !shell_on
            && !studio_on
            && !*self.routing.kbm_off
            && !multi_mouse
            && (clipped || recentering);
        let shape = if active && !*self.routing.kbm_off && !multi_mouse {
            shape
        } else {
            None
        };
        let game_hide = active
            && (multi_mouse
                || (!*self.routing.kbm_off && (hidden_show || hidden_shape || recentering)));
        let idle_hide = active && (*self.routing.kbm_off || focused_has_pad);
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
            (hw_shell_cursor && shell_ptr_visible).then(|| self.shell.ui.cursor_icon()),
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
            self.instances[f].send(&HostMsg::Note { text });
        }
        if let Some((hidden, still)) = c.take_pointer_change() {
            let text = if hidden {
                format!(
                    "session: the pointer hides: the mouse sat still while {} ({still} mouse moves that didn't move it left out)",
                    if *self.routing.kbm_off {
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
            self.instances[f].send(&HostMsg::Note { text });
        }
    }

    /// Starts the session with keyboard and mouse kept from the games (controllers only),
    /// unless a player explicitly chose keyboard and mouse.
    pub(super) fn set_kbm_off(&mut self, off: bool) {
        let any_explicit_kbm = self
            .routing
            .profiles
            .iter()
            .any(|p| p.is_kbm_only() || p.has_pinned_kbm());
        if off && !any_explicit_kbm {
            self.routing.kbm_off.set(true);
            self.cur().send(&HostMsg::Note { text: "input: keyboard and mouse to games are off (controllers only; overlay and Ctrl+Alt+1-4 still work)".into() });
        }
    }

    /// Rebuilds `self.routing.profiles` and `self.routing.seat_map` from `self.routing.inputs` and pushes
    /// flattened per-port pins and explicit flags to `Pads`.
    /// When every instance has <= 1 pad port, flat seat index equals instance index
    /// (100% compatible with classic 1-pad seating and tests). When any instance has >1
    /// pad ports, ports are flattened sequentially across instances.
    pub(super) fn rebuild_seat_map(&mut self) {
        let total = self
            .stagger
            .total_count
            .max(self.instances.len())
            .max(self.routing.inputs.len());
        self.routing.inputs.edit_if(|inputs| {
            if inputs.len() < total {
                inputs.resize(total, SlotInput::Auto);
                true
            } else {
                false
            }
        });
        let prev_seat_map = self.routing.seat_map.clone();
        let profiles: Vec<InstanceInputs> = self
            .routing
            .inputs
            .iter()
            .map(SlotInput::to_profile)
            .collect();
        self.routing.profiles.set(profiles);
        let any_multi = self.routing.profiles.iter().any(|p| p.pads.len() > 1);
        let mut seat_map: Vec<Vec<usize>> = Vec::with_capacity(total);
        let mut pins: Vec<Option<pad::DevicePin>> = Vec::new();
        let mut explicit: Vec<bool> = Vec::new();
        if !any_multi {
            for prof in self.routing.profiles.iter() {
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
            for prof in self.routing.profiles.iter() {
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
                    && let Some(&b) = self.pads.per.get(old_flat)
                {
                    new_per[new_flat] = b;
                }
            }
            self.pads.per = new_per;
            self.input.remap_last_pads(new_len, &old_to_new);
            self.input.pads().remap_seats(new_len, &old_to_new);
        }
        self.routing.seat_map.set(seat_map);
        let pads = self.input.pads();
        pads.set_pins(pins);
        pads.set_explicit_pads(explicit);
        self.routing.direct_sig = 0; // force direct routing refresh
    }

    /// True when >= 2 distinct physical mice are simultaneously routed to different
    /// instances (activates GPU virtual cursors). Whenever <= 1 mouse is active—even if
    /// multiple keyboards are split—returns `false` so `POINTER_LIVE_OS` retains 0.0 ms
    /// hardware cursor latency.
    pub(super) fn multi_mouse_active(&self) -> bool {
        let mut first_pinned: u64 = 0;
        let mut has_other_shared_mouse = false;
        for (i, prof) in self.routing.profiles.iter().enumerate() {
            if self.instances.get(i).is_some_and(|inst| inst.is_gone())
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
                    if !*self.routing.kbm_off && *self.focus == i {
                        has_other_shared_mouse = true;
                    }
                }
                KbmDeviceBinding::None => {}
            }
        }
        first_pinned != 0 && has_other_shared_mouse
    }

    /// Pushes updated pinned KB/M targets and the active shared-mouse target to the
    /// dedicated high-priority Raw Input thread whenever assignments, focus, target HWNDs,
    /// client sizes, or pause state change.
    pub(super) fn sync_direct_routing(&mut self, front: bool) {
        // Per-instance `active` already blocks only instances blocked by an open UI layer
        // (`pane_blocked_by_ui`) or WatchOnly; global `paused` applies only when the session
        // leaves foreground or KB/M is off so unblocked monitors stay live while `ShellUi` is open.
        let paused = !front || *self.routing.kbm_off;
        let shell_on = self.shell_active();
        let shell_mon = self.shell.monitor.unwrap_or(0);
        let multi_mouse = self.multi_mouse_active();
        let has_session = self.compositor.is_some();
        let mut sig = u64::from(paused) | (u64::from(multi_mouse) << 1);
        let mut any_routing = false;
        let mut shared_mouse_idx: Option<usize> = None;
        for (i, prof) in self.routing.profiles.iter().enumerate() {
            let has_block = self
                .instances
                .get(i)
                .is_some_and(|inst| inst.input.is_some());
            if !has_block {
                continue;
            }
            let hwnd = self
                .compositor
                .as_ref()
                .and_then(|c| c.source_hwnd(i))
                .unwrap_or(0);
            let wake_raw = platform::gpu_wake_raw(self.compositor.as_ref(), i);
            let (cw, ch) = self
                .instances
                .get(i)
                .and_then(|inst| inst.screen_size())
                .unwrap_or((1280, 720));
            let active = prof.mode != InstanceInputMode::WatchOnly
                && self.instances.get(i).is_some_and(|inst| !inst.is_gone())
                && !self.pane_blocked_by_ui(i);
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
                let other_mon = self
                    .compositor
                    .as_ref()
                    .is_some_and(|c| c.pane_monitor(i) != shell_mon);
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
            } else if has_session && i == *self.focus && prof.mouse == KbmDeviceBinding::Shared {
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
        if !any_routing && !self.routing.direct_active {
            return;
        }
        if any_routing && self.routing.direct_active && sig == self.routing.direct_sig {
            return;
        }
        self.routing.direct_sig = if any_routing { sig } else { 0 };
        self.routing.direct_active = any_routing;
        let mut routing = input_hub::DirectRouting {
            paused,
            ..Default::default()
        };
        for i in 0..self.routing.profiles.len() {
            let blocked = self.pane_blocked_by_ui(i);
            let other_mon = self
                .compositor
                .as_ref()
                .is_some_and(|c| c.pane_monitor(i) != shell_mon);
            let hwnd = self
                .compositor
                .as_ref()
                .and_then(|c| c.source_hwnd(i))
                .unwrap_or(0);
            let Some(inst) = self.instances.get_mut(i) else {
                continue;
            };
            let (cw, ch) = inst.screen_size().unwrap_or((1280, 720));
            let gone = inst.is_gone();
            let Some(block) = inst.input.as_mut() else {
                continue;
            };
            let prof = &self.routing.profiles[i];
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
                        self.compositor.as_ref(),
                        i,
                        block,
                        hwnd,
                        cw,
                        ch,
                        pinned_vc,
                        active,
                    ),
                );
                true
            } else if shared_mouse_idx == Some(i) {
                routing.shared_mouse = Some(platform::make_direct_mouse_target(
                    self.compositor.as_ref(),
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
        self.input.set_direct_routing(routing);
    }

    /// What each player plays with, for a session just started: each one's said in
    /// their game's log, and the session starts with the keyboard player's pane focused.
    pub(super) fn set_inputs(&mut self, mut inputs: Vec<SlotInput>) {
        let total = self.stagger.total_count.max(self.instances.len());
        inputs.resize(total, SlotInput::Auto);
        self.routing.inputs.set(inputs);
        self.rebuild_seat_map();
        let has_kbm = self
            .routing
            .profiles
            .iter()
            .any(InstanceInputs::wants_shared_kbm_focus);
        for k in 0..self.instances.len() {
            let what = match &self.routing.inputs[k] {
                SlotInput::Auto => "a controller (the first one used that no other player has), and the keyboard and mouse while their pane has the focus".to_string(),
                SlotInput::KeyboardMouse => "the keyboard and mouse, never a controller".to_string(),
                SlotInput::Controller if has_kbm => "a controller (clicking their pane won't pull the keyboard and mouse onto it; Ctrl+Alt+1-9 still can)".to_string(),
                SlotInput::Controller => "a controller; the keyboard and mouse only while their pane has the focus".to_string(),
                SlotInput::Device(pin) if has_kbm => format!("pinned device {} (clicking their pane won't pull the keyboard and mouse onto it; Ctrl+Alt+1-9 still can)", pin.to_token()),
                SlotInput::Device(pin) => format!("pinned device {}; the keyboard and mouse only while their pane has the focus", pin.to_token()),
                SlotInput::Custom(p) => format!("custom profile {}", p.to_token()),
            };
            self.instances[k].send(&HostMsg::Note {
                text: format!("input: player {} plays with {what}", k + 1),
            });
        }
        if let Some(k) = self
            .routing
            .profiles
            .iter()
            .position(InstanceInputs::wants_shared_kbm_focus)
            && k < self.instances.len()
        {
            self.instances[k].send(&HostMsg::Note { text: format!("input: the session starts with player {}'s pane focused: theirs are the keyboard and mouse", k + 1) });
            self.set_focus(k);
        }
    }

    /// Live mid-session update of instance `k`'s composable `InstanceInputs` profile
    /// (called from the live Input Stage / Overlay without restarting any game copy).
    pub fn apply_live_profile(&mut self, k: usize, profile: InstanceInputs) {
        if k >= self.stagger.total_count.max(self.instances.len()) {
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
        let mut next_inputs = self.routing.inputs.clone();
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
        next_inputs[k] = profile.into_slot_input();
        self.routing.inputs.set(next_inputs);
        self.rebuild_seat_map();
        if let Some(inst) = self.instances.get(k) {
            inst.send(&HostMsg::Note {
                text: format!(
                    "input: live profile updated for player {} -> {token}",
                    k + 1
                ),
            });
        }
    }

    /// Whether a mouse click on pane `i` may switch keyboard-and-mouse focus to it.
    /// When a player explicitly chose keyboard and mouse, clicking an explicit
    /// controller player's pane won't steal focus onto it (Ctrl+Alt+1-9 still can).
    pub(super) fn click_can_focus(&self, i: usize) -> bool {
        let has_kbm = self
            .routing
            .profiles
            .iter()
            .any(InstanceInputs::wants_shared_kbm_focus);
        !(has_kbm
            && self
                .routing
                .inputs
                .get(i)
                .is_some_and(SlotInput::is_controller))
    }

    /// Whether each flattened controller seat may take a controller now (`Pads::set_open`);
    /// None for a copy alone. Includes planned seats waiting on staggered launch so boot
    /// pre-seating works while copy 0 is starting up.
    pub(super) fn seat_open(&self) -> Option<Vec<pad::Open>> {
        let total = self.stagger.total_count.max(self.instances.len());
        if self.compositor.is_none() || total <= 1 {
            return None;
        }
        let flat_count = self
            .routing
            .seat_map
            .iter()
            .flat_map(|v| v.iter().copied())
            .max()
            .map_or(0, |m| m + 1)
            .max(total);
        let mut open = vec![pad::Open::No; flat_count];
        for (k, ports) in self.routing.seat_map.iter().enumerate() {
            if self.instances.get(k).is_some_and(|i| i.is_gone()) {
                continue;
            }
            let Some(prof) = self.routing.profiles.get(k) else {
                continue;
            };
            if prof.mode == InstanceInputMode::WatchOnly {
                continue;
            }
            for (port_idx, &flat) in ports.iter().enumerate() {
                let state = match prof.pads.get(port_idx).copied() {
                    Some(PadPortBinding::Auto) if self.routing.kbm_player.get(k) == Some(&true) => {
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
        for (inst, ports) in self.routing.seat_map.iter().enumerate() {
            if let Some(port) = ports.iter().position(|&s| s == flat) {
                return Some((inst, port));
            }
        }
        None
    }

    /// Reads the controllers, once for the tick.
    pub(super) fn poll_pads(&mut self) {
        let open = self.seat_open();
        let dev_changed = self.input.take_device_changed();
        let pads = self.input.pads();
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
        self.pads = PadFrame {
            all,
            per: pads.per.clone(),
            spare: pads.spare,
            homes: std::mem::take(&mut pads.homes),
        };
        if dev_changed || !seated.is_empty() || !confirmed.is_empty() {
            if dev_changed {
                self.routing.kbm_devices_at = None;
            }
            self.bump_external_view();
        }
        let session =
            self.compositor.is_some() && self.stagger.total_count.max(self.instances.len()) > 1;
        for (seat, name) in seated.into_iter().chain(confirmed) {
            let (inst_idx, port_idx) = self.instance_for_flat_seat(seat).unwrap_or((seat, 0));
            let to = if inst_idx < self.instances.len() {
                inst_idx
            } else {
                *self.focus
            };
            // Its player is told which controller is theirs now, with more than one
            // player (one playing alone needn't be).
            let product = session
                .then(|| self.input.pads().product_name(seat))
                .flatten();
            let named = product
                .as_ref()
                .map(|p| format!(", {p:?}"))
                .unwrap_or_default();
            let port_suffix = if self
                .routing
                .seat_map
                .get(inst_idx)
                .is_some_and(|p| p.len() > 1)
            {
                format!(" port {}", port_idx + 1)
            } else {
                String::new()
            };
            let text = format!(
                "input: {name}{named} claimed seat {seat} (player {}{port_suffix})",
                inst_idx + 1
            );
            if self.instances[to].first_state {
                peerparty_launcher_rt::logging::note(self.instances[to].pid, &text);
            } else {
                self.instances[to].send(&HostMsg::Note { text });
            }
            // Why a player who'd used the keyboard got a controller anyway.
            if session && port_idx == 0 && self.routing.kbm_player.get(inst_idx) == Some(&false) {
                let (keys, all) = if self.routing.kbm_seen.pane == inst_idx {
                    (self.routing.kbm_seen.key_count, self.routing.kbm_seen.count)
                } else {
                    (0, 0)
                };
                let text = format!(
                    "input: player {} wasn't the keyboard player yet ({keys} keys, {all} presses counted in their pane; {KBM_PLAYER_KEY_PRESSES} key or {KBM_PLAYER_PRESSES} presses make one, and presses into a startup dialog, the overlay or another window don't count)",
                    inst_idx + 1
                );
                if self.instances[to].first_state {
                    peerparty_launcher_rt::logging::note(self.instances[to].pid, &text);
                } else {
                    self.instances[to].send(&HostMsg::Note { text });
                }
            }
            if let Some(p) = product
                && self.prefs.toasts
            {
                if inst_idx < self.overlay.panes.len() {
                    self.overlay.panes[inst_idx].overlay.toast(
                        peerparty_launcher_rt::t!("toast.pad_connected", name = p),
                        peerparty_launcher_rt::t!("toast.pad_connected_detail", n = inst_idx + 1),
                    );
                } else {
                    self.stagger
                        .pending_seat_toasts
                        .retain(|(s, _)| *s != inst_idx);
                    self.stagger.pending_seat_toasts.push((inst_idx, p));
                }
            }
        }
        for text in notes {
            if self.cur().first_state {
                peerparty_launcher_rt::logging::note(self.cur().pid, &text);
            } else {
                self.cur().send(&HostMsg::Note { text });
            }
        }
    }

    /// A split-screen session: a player with no controller yet who presses keys and
    /// mouse buttons in their pane (while it has the focus) plays with the keyboard and
    /// mouse, so a controller used next goes to another player first (`seat_open`).
    /// Clicks or keypresses aimed at a Win32 startup dialog (e.g. safe-mode / optimal
    /// settings prompts) are ignored so dismissing a prompt never claims keyboard play.
    pub(super) fn watch_keyboard(&mut self, front: bool) {
        if self.compositor.is_none() || self.instances.len() <= 1 {
            return;
        }
        let presses = self.input.kbm_presses();
        let new = presses.saturating_sub(self.routing.kbm_seen.last);
        self.routing.kbm_seen.last = presses;
        let key_presses = self.input.kbm_key_presses();
        let new_keys = key_presses.saturating_sub(self.routing.kbm_seen.last_keys);
        self.routing.kbm_seen.last_keys = key_presses;
        let f = *self.focus;
        // Early-out before Win32 foreground/class queries on quiet 60 Hz ticks.
        if (new == 0 && new_keys == 0)
            || !front
            || *self.routing.kbm_off
            || self.pane_blocked_by_ui(f)
            || self.routing.kbm_player.get(f) != Some(&false)
            || self.routing.inputs.get(f) != Some(&SlotInput::Auto)
        {
            return;
        }
        let fg = desktop::foreground();
        let comp_front = self
            .compositor
            .as_ref()
            .is_none_or(|c| c.hwnd() == 0 || desktop::in_front(std::process::id()));
        if fg.dialog || !comp_front {
            return;
        }
        if self.routing.kbm_seen.pane != f {
            self.routing.kbm_seen.pane = f;
            self.routing.kbm_seen.count = 0;
            self.routing.kbm_seen.key_count = 0;
        }
        let info = self.input.pads().seat_info();
        let has_confirmed_pad = self.routing.seat_map.get(f).is_some_and(|ports| {
            ports.iter().any(|&s| {
                info.get(s).is_some_and(Option::is_some) && !self.input.pads().is_tentative(s)
            })
        });
        if has_confirmed_pad {
            return;
        }
        self.routing.kbm_seen.count += new;
        self.routing.kbm_seen.key_count += new_keys;
        if self.routing.kbm_seen.key_count >= KBM_PLAYER_KEY_PRESSES
            || self.routing.kbm_seen.count >= KBM_PLAYER_PRESSES
        {
            self.routing.kbm_player[f] = true;
            let text = format!(
                "input: player {} plays with the keyboard and mouse ({} keys, {} total presses in their pane, no controller of theirs used yet): a controller used next goes to another player first",
                f + 1,
                self.routing.kbm_seen.key_count,
                self.routing.kbm_seen.count
            );
            self.instances[f].send(&HostMsg::Note { text });
            let flats: Vec<usize> = self.routing.seat_map.get(f).cloned().unwrap_or_default();
            for flat in flats {
                if let Some((to_flat, pad_name)) = self.input.pads().migrate_tentative(flat) {
                    let (to_inst, _) = self.instance_for_flat_seat(to_flat).unwrap_or((to_flat, 0));
                    let msg = format!(
                        "input: player {} started on keyboard and mouse; handed untouched controller {pad_name} to player {}",
                        f + 1,
                        to_inst + 1
                    );
                    self.instances[f].send(&HostMsg::Note { text: msg.clone() });
                    if to_inst != f && to_inst < self.instances.len() {
                        self.instances[to_inst].send(&HostMsg::Note { text: msg });
                    }
                }
            }
        }
    }

    /// The players on this PC, for an open overlay's Players page.
    pub(super) fn seats(&mut self, me: usize) -> Option<ui::Seats> {
        if self.compositor.is_none() || self.instances.len() <= 1 {
            return None;
        }
        let info = self.input.pads().seat_info();
        let n = self.instances.len();
        let takes_pad = |k: usize, s: &SessionHost| {
            !s.instances[k].is_gone() && s.routing.seat_map.get(k).is_some_and(|p| !p.is_empty())
        };
        let pad_players = (0..n).filter(|&k| takes_pad(k, self)).count();
        let players = (0..n)
            .map(|k| {
                let ports = self
                    .routing
                    .seat_map
                    .get(k)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let seated_ports: Vec<_> = ports
                    .iter()
                    .filter_map(|&flat| info.get(flat).cloned().flatten())
                    .collect();
                let prof = self.routing.profiles.get(k);
                let detail = if self.instances[k].is_gone() {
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
                        None if self.routing.kbm_player.get(k) == Some(&true) => {
                            peerparty_launcher_rt::t!("overlay.seat_later").to_string()
                        }
                        None => peerparty_launcher_rt::t!("overlay.seat_none").to_string(),
                    }
                };
                let can_add_pad = !self.instances[k].is_gone()
                    && ports.len() < peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE;
                ui::PlayerSeat {
                    detail,
                    can_swap: takes_pad(k, self) && pad_players > 1,
                    can_free: takes_pad(k, self) && !seated_ports.is_empty(),
                    can_add_pad,
                }
            })
            .collect();
        Some(ui::Seats {
            players,
            me,
            keyboard: (!*self.routing.kbm_off).then_some(*self.focus),
        })
    }

    /// Player `k`'s primary controller trades places with the next player's who plays with one.
    pub(super) fn swap_seat(&mut self, k: usize, asked_by: usize) {
        let n = self.instances.len();
        let takes_pad = |j: usize| {
            !self.instances[j].is_gone()
                && self.routing.seat_map.get(j).is_some_and(|p| !p.is_empty())
        };
        let Some(other) = (1..n).map(|d| (k + d) % n).find(|&j| takes_pad(j)) else {
            return;
        };
        let Some(&flat_a) = self.routing.seat_map.get(k).and_then(|p| p.first()) else {
            return;
        };
        let Some(&flat_b) = self.routing.seat_map.get(other).and_then(|p| p.first()) else {
            return;
        };
        self.input.pads().swap(flat_a, flat_b);
        let need = flat_a.max(flat_b) + 1;
        if self.pads.per.len() < need {
            self.pads.per.resize(need, 0);
        }
        self.pads.per.swap(flat_a, flat_b);
        for j in [k, other] {
            if j < self.overlay.panes.len() {
                let pad = self.pane_pad(j);
                if self.overlay.panes[j].visible {
                    self.overlay.panes[j].nav.pad_prev = pad;
                    self.overlay.panes[j].nav.repeat.reset();
                } else if pad & PAD_BUTTONS != 0 {
                    self.overlay.panes[j].nav.pads_held = Some(Instant::now());
                }
            }
        }
        let text = format!(
            "input: player {} and player {} traded controllers (asked from player {}'s overlay)",
            k + 1,
            other + 1,
            asked_by + 1
        );
        for j in [k, other] {
            self.instances[j].send(&HostMsg::Note { text: text.clone() });
        }
    }

    /// Player `k`'s controller(s) are let go: the next controller used takes their seat.
    pub(super) fn free_seat(&mut self, k: usize, asked_by: usize) {
        let flats: Vec<usize> = self.routing.seat_map.get(k).cloned().unwrap_or_default();
        for flat in flats {
            self.input.pads().free(flat);
        }
        let text = format!(
            "input: player {}'s controller let go (asked from player {}'s overlay): the next controller used takes their seat",
            k + 1,
            asked_by + 1
        );
        self.instances[k].send(&HostMsg::Note { text });
    }

    /// The keyboard and mouse go `d` steps on (wrapping through active players and Off).
    pub(super) fn keyboard_step(&mut self, d: i32) {
        let mut opts: Vec<Option<usize>> = (0..self.instances.len())
            .filter(|&j| !self.instances[j].is_gone())
            .map(Some)
            .collect();
        opts.push(None);
        let cur = if *self.routing.kbm_off {
            None
        } else {
            Some(*self.focus)
        };
        let at = opts.iter().position(|&o| o == cur).unwrap_or(0) as i32;
        match opts[(at + d).rem_euclid(opts.len() as i32) as usize] {
            Some(j) => {
                self.routing.kbm_off.set(false);
                let text = format!(
                    "input: the keyboard and mouse go to player {} (from the overlay)",
                    j + 1
                );
                self.instances[j].send(&HostMsg::Note { text });
                self.set_focus(j);
            }
            None => {
                self.routing.kbm_off.set(true);
                self.cur().send(&HostMsg::Note { text: "input: keyboard and mouse to games turned off (controllers only, from the overlay)".into() });
            }
        }
    }

    /// Copy `i`'s player's controller(s) this tick: a copy alone reads every controller; a
    /// session's copy reads the controller(s) mapped to its ports, and the focused copy
    /// also reads any unseated spare controllers.
    pub(super) fn pane_pad(&self, i: usize) -> u32 {
        if self.compositor.is_none() || self.instances.len() <= 1 {
            return self.pads.all;
        }
        let own = if let Some(ports) = self.routing.seat_map.get(i) {
            ports.iter().fold(0u32, |acc, &flat| {
                acc | self.pads.per.get(flat).copied().unwrap_or(0)
            })
        } else {
            match self.instances.get(i).map(|c| &c.spec.input_assignment) {
                Some(InputAssignment::Controller { index }) => usize::try_from(*index)
                    .ok()
                    .and_then(|k| self.pads.per.get(k))
                    .copied()
                    .unwrap_or(0),
                _ => 0,
            }
        };
        let spare = if i == *self.focus {
            self.pads
                .per
                .iter()
                .enumerate()
                .filter(|(k, _)| {
                    self.instance_for_flat_seat(*k).is_none() && self.instance_for_pad(*k).is_none()
                })
                .fold(self.pads.spare, |a, (_, b)| a | b)
        } else {
            0
        };
        own | spare
    }

    /// Whose overlay a Home press on the controller of flat seat `k` (None: one without a
    /// seat) is for: the copy that seat was given, else the focused one.
    pub(super) fn pane_for_pad(&self, k: Option<usize>) -> usize {
        if self.compositor.is_none() {
            return *self.focus;
        }
        k.and_then(|k| {
            self.instance_for_flat_seat(k)
                .map(|(inst, _)| inst)
                .or_else(|| self.instance_for_pad(k))
        })
        .unwrap_or(*self.focus)
    }

    /// The hotkeys that open the overlay in this game: the ones that are on, but not one
    /// a store overlay loaded in the game opens on too (`usable_hotkeys`). In a
    /// split-screen session PeerParty's compositor window holds the foreground, so no
    /// store overlay opens on its hotkey.
    pub(super) fn hotkeys(&self) -> [(bool, u32); 4] {
        let hk = &self.prefs.hotkeys;
        let foreign: &[String] = if self.compositor.is_some() {
            &[]
        } else {
            &self.overlay.panes[*self.focus].overlay.state.foreign
        };
        let on = usable_hotkeys(
            [hk.shift_tab, hk.shift_f3, hk.shift_f1, hk.shift_f2],
            foreign,
            self.guide_opens() || self.chord_opens(),
        );
        [
            (on[0], VK_TAB),
            (on[1], VK_F3),
            (on[2], VK_F1),
            (on[3], VK_F2),
        ]
    }

    /// The first hotkey that is on but left to a store's overlay in this game, with
    /// that store's name.
    pub(super) fn key_left(&self) -> Option<(&'static str, &'static str)> {
        let hk = &self.prefs.hotkeys;
        let on = [hk.shift_tab, hk.shift_f3, hk.shift_f1, hk.shift_f2];
        let usable = self.hotkeys();
        (0..4)
            .find(|&i| on[i] && !usable[i].0)
            .map(|i| (HOTKEY_NAMES[i], HOTKEY_OWNERS[i].1))
    }

    /// The hotkeys that are on.
    pub(super) fn key_names(&self) -> Vec<&'static str> {
        self.hotkeys()
            .iter()
            .zip(HOTKEY_NAMES)
            .filter(|((on, _), _)| *on)
            .map(|(_, n)| n)
            .collect()
    }

    /// What opens the overlay, for notifications: "Shift+Tab / Shift+F3 or the Home /
    /// Xbox Guide button".
    pub(super) fn open_hint(&self) -> String {
        let mut parts = Vec::new();
        let keys = self.key_names().join(" / ");
        if !keys.is_empty() {
            parts.push(keys);
        }
        if self.guide_opens() {
            parts.push(peerparty_launcher_rt::t!("overlay.home_button").to_string());
        }
        if self.chord_opens() {
            parts.push(peerparty_launcher_rt::t!(
                "hint.chord_held",
                buttons = pad::names(self.effective_chord())
            ));
        }
        match parts.len() {
            0 => peerparty_launcher_rt::t!("hint.games_own_button").into(),
            1 => parts.remove(0),
            n => peerparty_launcher_rt::t!(
                "hint.or",
                first = parts[..n - 1].join(", "),
                last = parts[n - 1]
            ),
        }
    }

    /// Concise shortcut hint for the launch-time in-game toast and launching banner,
    /// tailored to couch/handheld vs desktop controller/keyboard setups.
    pub(super) fn overlay_toast_hint(&self) -> Option<String> {
        let chord = self.effective_chord();
        let has_chord = self.chord_opens() && chord.count_ones() >= 2;
        let has_guide = self.guide_opens();
        let keys = self.key_names().join(" / ");
        let mut parts: Vec<String> = Vec::new();
        if is_couch_session() {
            if has_chord {
                parts.push(peerparty_launcher_rt::t!(
                    "hint.chord_held",
                    buttons = pad::names(chord)
                ));
            }
            if has_guide {
                parts.push(peerparty_launcher_rt::t!("overlay.home_button").to_string());
            }
            if parts.is_empty() && !keys.is_empty() {
                parts.push(keys);
            }
        } else {
            if !keys.is_empty() {
                parts.push(keys);
            }
            let has_pad = !self.pads.per.is_empty() || self.pads.all != 0;
            if has_pad || parts.is_empty() {
                if has_guide {
                    parts.push(peerparty_launcher_rt::t!("overlay.home_button").to_string());
                }
                if has_chord {
                    parts.push(peerparty_launcher_rt::t!(
                        "hint.chord_held",
                        buttons = pad::names(chord)
                    ));
                }
            }
        }
        match parts.len() {
            0 => None,
            1 => Some(parts.remove(0)),
            n => Some(peerparty_launcher_rt::t!(
                "hint.or",
                first = parts[..n - 1].join(", "),
                last = parts[n - 1]
            )),
        }
    }

    /// What closes it (besides B), for the overlay's footer. The Home button only opens.
    pub(super) fn close_hint(&self) -> String {
        let mut parts = self.key_names();
        parts.push("Esc");
        parts.join(" / ")
    }

    /// Every overlay's footer names what closes it.
    pub(super) fn refresh_hints(&mut self) {
        let hint = self.close_hint();
        for p in &mut self.overlay.panes {
            if p.overlay.hotkey_hint != hint {
                p.overlay.hotkey_hint = hint.clone();
                p.render.dirty = true;
            }
        }
    }

    pub(super) fn guide_opens(&self) -> bool {
        guide_opens(&self.prefs)
    }

    pub(super) fn effective_chord(&self) -> u32 {
        effective_chord(&self.prefs, is_couch_session())
    }

    pub(super) fn chord_opens(&self) -> bool {
        self.effective_chord().count_ones() >= 2
    }
}
