//! Per-instance input snapshot publishing (composable profiles and legacy assignments).

use peerparty_protocol::input_shm::{
    INPUT_FLAG_CLAIM_PRESS, INPUT_FLAG_PAD_STANDBY, InputMode, InputSnapshot, PaneProjection,
    VirtualPad, VirtualWheel,
};
use peerparty_protocol::session::{ANY_KEYBOARD, InputAssignment};
use peerparty_rt::launch_types::{InstanceInputMode, InstanceInputs, KbmDeviceBinding};

use super::overlay::{apply_pad_held, merge_overlay_kbm, merge_overlay_pad, pane_hwnd_for};
#[cfg(any(windows, unix))]
use super::raw_kbm;
use super::routing::{
    Kbm, RouteCtx, RouteDevices, apply_kbm_profile, assign_non_xinput_slots, compute_pad_standby,
    reading_pad, reading_wheel, route, route_profile_from,
};
use super::{FocusTarget, InputHub, InputInstance, pad};

impl InputHub {
    fn collect_pinned_kbm<I: InputInstance>(
        &mut self,
        instances: &[I],
        profiles: &[InstanceInputs],
    ) {
        self.scratch_pinned_kbs.clear();
        self.scratch_pinned_mice.clear();
        for (i, p) in profiles.iter().enumerate() {
            if p.mode == InstanceInputMode::WatchOnly
                || !instances.get(i).is_some_and(|inst| !inst.is_gone())
            {
                continue;
            }
            if let KbmDeviceBinding::Pinned(k) = p.keyboard {
                self.scratch_pinned_kbs.push(k);
            }
            if let KbmDeviceBinding::Pinned(m) = p.mouse {
                self.scratch_pinned_mice.push(m);
            }
        }
    }

    /// Fast mouse/keyboard publish for composable `InstanceInputs` profiles (runs between
    /// full ticks when only mouse/keyboard moved).
    pub fn publish_kbm_profiles<I: InputInstance>(
        &mut self,
        instances: &mut [I],
        profiles: &[InstanceInputs],
        multi_mouse: bool,
        (focus, focus_cursor, focus_pane, pane_hwnds): FocusTarget<'_>,
    ) {
        self.kbm_focus = focus;
        self.collect_pinned_kbm(instances, profiles);
        let any_kbm = focus.is_some()
            || !self.scratch_pinned_kbs.is_empty()
            || !self.scratch_pinned_mice.is_empty();
        let pinned_kbs = &self.scratch_pinned_kbs;
        let pinned_mice = &self.scratch_pinned_mice;
        let mut pending = std::mem::take(&mut self.scratch_pending_publish);
        pending.clear();
        {
            #[cfg(any(windows, unix))]
            let kbm_guard = any_kbm.then(|| raw_kbm().lock());
            #[cfg(any(windows, unix))]
            let empty_kbm = Kbm::default();
            #[cfg(any(windows, unix))]
            let k: &Kbm = match kbm_guard.as_ref() {
                Some(g) => g,
                None => &empty_kbm,
            };
            #[cfg(not(any(windows, unix)))]
            let k: &Kbm = &self.kbm;
            for (idx, inst) in instances.iter_mut().enumerate() {
                let Some(block) = inst.input_block_mut() else {
                    continue;
                };
                let Some(mut s) = block.last.filter(|s| s.mode == InputMode::Virtual) else {
                    continue;
                };
                let Some(prof) = profiles.get(idx) else {
                    continue;
                };
                if prof.mode == InstanceInputMode::WatchOnly {
                    continue;
                }
                let is_focus = focus == Some(idx);
                let is_remote_overlay = self.remote_overlay.is_some_and(|ov| ov.instance == idx);
                let has_pinned = matches!(prof.keyboard, KbmDeviceBinding::Pinned(_))
                    || matches!(prof.mouse, KbmDeviceBinding::Pinned(_));
                let prev = s;
                let prev_remote_kbm = block.remote_kbm();
                let pane_hwnd = pane_hwnd_for(pane_hwnds, idx, focus_pane.compositor_hwnd);
                let idle_pane = PaneProjection {
                    compositor_hwnd: pane_hwnd,
                    ..Default::default()
                };
                if !is_focus
                    && !has_pinned
                    && !is_remote_overlay
                    && prev_remote_kbm == (false, false)
                    && prev.pane == idle_pane
                    && prev.mouse == Default::default()
                    && prev.keyboard == Default::default()
                {
                    continue;
                }
                let active_focus_pane = PaneProjection {
                    compositor_hwnd: pane_hwnd,
                    ..focus_pane
                };
                s.pane = idle_pane;
                apply_kbm_profile(
                    &mut s,
                    prof,
                    &k.keyboards,
                    &k.mice,
                    (pinned_kbs, pinned_mice),
                    (is_focus, multi_mouse, focus_cursor, active_focus_pane),
                );
                let (mut rm, mut rk) = (false, false);
                if let Some(ov) = self.remote_overlay
                    && ov.instance == idx
                {
                    rm = ov.mouse.active;
                    rk = ov.keyboard.active;
                    merge_overlay_kbm(&mut s, &ov);
                }
                if s != prev || (rm, rk) != prev_remote_kbm {
                    pending.push((idx, s, rm, rk));
                }
            }
            #[cfg(any(windows, unix))]
            drop(kbm_guard);
        }
        for (idx, s, rm, rk) in pending.drain(..) {
            if let Some(block) = instances
                .get_mut(idx)
                .and_then(InputInstance::input_block_mut)
            {
                block.set_remote_kbm(rm, rk);
                block.publish(&s);
            }
        }
        self.scratch_pending_publish = pending;
    }

    /// Fast controller-only publish for composable `InstanceInputs` profiles (runs between
    /// full ticks when an event-driven HID/evdev reader wakes the session host).
    /// Updates only `MultiPadsBlock` (and `VirtualWheel`) for copies already in
    /// `InputMode::Virtual` that are not blocked by an open overlay or `pads_held`.
    pub fn publish_pads_profiles<I: InputInstance>(
        &mut self,
        instances: &mut [I],
        profiles: &[InstanceInputs],
        seat_map: &[Vec<usize>],
        open: &[bool],
        pads_held: &[bool],
    ) {
        if !instances.iter().any(|i| i.has_input_block()) {
            return;
        }
        self.refresh_pad_scratch();
        for (idx, inst) in instances.iter_mut().enumerate() {
            if inst.is_gone()
                || open.get(idx).copied().unwrap_or(false)
                || pads_held.get(idx).copied().unwrap_or(false)
            {
                continue;
            }
            let Some(prof) = profiles.get(idx) else {
                continue;
            };
            if prof.mode == InstanceInputMode::WatchOnly {
                continue;
            }
            let Some(block) = inst.input_block_mut() else {
                continue;
            };
            let Some(mut s) = block.last.filter(|s| s.mode == InputMode::Virtual) else {
                continue;
            };
            let flat_seats = seat_map.get(idx).map(Vec::as_slice).unwrap_or(&[]);
            let mut pads =
                [VirtualPad::default(); peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE];
            let mut pad_count = 0usize;
            let mut claim_mask = 0u32;
            let mut wheel = VirtualWheel::default();
            for (port, &flat) in flat_seats
                .iter()
                .take(peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE)
                .enumerate()
            {
                let p = self.scratch_pads.get(flat).copied().unwrap_or_default();
                if self
                    .scratch_pad_claim_press
                    .get(flat)
                    .copied()
                    .unwrap_or(false)
                {
                    claim_mask |= 1u32 << port;
                }
                if !wheel.connected
                    && let Some(w) = self.scratch_pad_wheels.get(flat).and_then(|w| *w)
                {
                    wheel = w;
                }
                if let Some(dst) = pads.get_mut(port) {
                    *dst = p;
                    pad_count = port + 1;
                }
            }
            if claim_mask & 1 != 0 {
                s.flags |= INPUT_FLAG_CLAIM_PRESS;
            } else {
                s.flags &= !INPUT_FLAG_CLAIM_PRESS;
            }
            if let Some(slice) = pads.get(..pad_count) {
                s = s.with_pads(slice);
            }
            s.pad_claim_mask = claim_mask;
            s.wheel = wheel;
            if let Some(ov) = self.remote_overlay
                && ov.instance == idx
            {
                merge_overlay_pad(&mut s, &ov);
            }
            block.publish(&s);
        }
    }

    /// Refreshes `scratch_pads`, `scratch_pad_wheels`, and `scratch_pad_claim_press`
    /// from the latest controller poll without allocating `Vec`s, `String`s, or cloning `HashMap`s.
    fn refresh_pad_scratch(&mut self) {
        self.pads.fill_readings(&mut self.scratch_readings, false);
        self.last_pads
            .resize(self.scratch_readings.len(), (pad::State::default(), 0));
        self.scratch_pads.clear();
        self.scratch_pad_wheels.clear();
        self.scratch_pad_claim_press.clear();
        for (r, (last, packet)) in self.scratch_readings.iter().zip(self.last_pads.iter_mut()) {
            let Some(r) = r else {
                self.scratch_pads.push(VirtualPad::default());
                self.scratch_pad_wheels.push(None);
                self.scratch_pad_claim_press.push(false);
                continue;
            };
            if r.state != *last {
                *last = r.state;
                *packet = packet.wrapping_add(1);
            }
            self.scratch_pads.push(reading_pad(r, *packet));
            self.scratch_pad_wheels.push(reading_wheel(r));
            self.scratch_pad_claim_press.push(r.claim_press);
        }
        assign_non_xinput_slots(&mut self.scratch_pads);
    }

    /// Full session publish using composable `InstanceInputs` profiles and per-instance
    /// `seat_map` (`0..=8` flat controller seats per instance).
    pub fn publish_session_profiles<I: InputInstance>(
        &mut self,
        instances: &mut [I],
        profiles: &[InstanceInputs],
        seat_map: &[Vec<usize>],
        (open, pads_held): (&[bool], &[bool]),
        multi_mouse: bool,
        (focus, focus_cursor, focus_pane, pane_hwnds): FocusTarget<'_>,
    ) {
        if !instances.iter().any(|i| i.has_input_block()) {
            return;
        }
        let any_kbm = focus.is_some() || profiles.iter().any(InstanceInputs::has_pinned_kbm);
        if any_kbm {
            self.want_kbm();
        }
        self.refresh_pad_scratch();
        let has_any_physical_pad = self.pads.has_any_physical_pad();
        if self.standby_latched.len() < instances.len() {
            self.standby_latched.resize(instances.len(), false);
        }
        let is_open = |i: usize| open.get(i).copied().unwrap_or(false);
        let is_held = |i: usize| pads_held.get(i).copied().unwrap_or(false);
        self.kbm_focus = focus.filter(|&f| !is_open(f));
        self.collect_pinned_kbm(instances, profiles);
        let mut pad_notes_needed: Vec<(usize, InputSnapshot)> = Vec::new();
        let mut pending_publish = std::mem::take(&mut self.scratch_pending_publish);
        pending_publish.clear();
        {
            #[cfg(any(windows, unix))]
            let mut kbm_guard = any_kbm.then(|| raw_kbm().lock());
            #[cfg(any(windows, unix))]
            let empty_kbm = Kbm::default();
            #[cfg(any(windows, unix))]
            let kbm: &Kbm = if let Some(kbm_mut) = kbm_guard.as_deref_mut() {
                self.scratch_pinned_bounds.clear();
                let pinned_bounds = &mut self.scratch_pinned_bounds;
                let unpinned = &mut self.scratch_unpinned_mice;
                for (idx, inst) in instances.iter().enumerate() {
                    if !inst.has_input_block() {
                        continue;
                    }
                    if let Some(prof) = profiles.get(idx)
                        && let KbmDeviceBinding::Pinned(ms_key) = prof.mouse
                        && let Some((w, h)) = inst.screen_size()
                    {
                        pinned_bounds.push(ms_key);
                        kbm_mut.set_bounds(ms_key, w, h);
                    }
                }
                if multi_mouse
                    && let Some(f) = focus
                    && profiles
                        .get(f)
                        .is_some_and(|p| p.mouse == KbmDeviceBinding::Shared)
                    && let Some((w, h)) = instances.get(f).and_then(|inst| inst.screen_size())
                {
                    unpinned.clear();
                    unpinned.extend(
                        kbm_mut
                            .mice
                            .keys()
                            .copied()
                            .filter(|id| !pinned_bounds.contains(id)),
                    );
                    for &id in unpinned.iter() {
                        kbm_mut.set_bounds(id, w, h);
                    }
                }
                &*kbm_mut
            } else {
                &empty_kbm
            };
            #[cfg(not(any(windows, unix)))]
            let kbm: &Kbm = {
                let kbm_mut: &mut Kbm = &mut self.kbm;
                if any_kbm {
                    self.scratch_pinned_bounds.clear();
                    let pinned_bounds = &mut self.scratch_pinned_bounds;
                    let unpinned = &mut self.scratch_unpinned_mice;
                    for (idx, inst) in instances.iter().enumerate() {
                        if !inst.has_input_block() {
                            continue;
                        }
                        if let Some(prof) = profiles.get(idx)
                            && let KbmDeviceBinding::Pinned(ms_key) = prof.mouse
                            && let Some((w, h)) = inst.screen_size()
                        {
                            pinned_bounds.push(ms_key);
                            kbm_mut.set_bounds(ms_key, w, h);
                        }
                    }
                    if multi_mouse
                        && let Some(f) = focus
                        && profiles
                            .get(f)
                            .is_some_and(|p| p.mouse == KbmDeviceBinding::Shared)
                        && let Some((w, h)) = instances.get(f).and_then(|inst| inst.screen_size())
                    {
                        unpinned.clear();
                        unpinned.extend(
                            kbm_mut
                                .mice
                                .keys()
                                .copied()
                                .filter(|id| !pinned_bounds.contains(id)),
                        );
                        for &id in unpinned.iter() {
                            kbm_mut.set_bounds(id, w, h);
                        }
                    }
                }
                &*kbm_mut
            };
            let default_prof = InstanceInputs::default();
            for (idx, inst) in instances.iter().enumerate() {
                let prof = profiles.get(idx).unwrap_or(&default_prof);
                let flat_seats = seat_map.get(idx).map(Vec::as_slice).unwrap_or(&[]);
                let pane_hwnd = pane_hwnd_for(pane_hwnds, idx, focus_pane.compositor_hwnd);
                let idle_pane = PaneProjection {
                    compositor_hwnd: pane_hwnd,
                    ..Default::default()
                };
                let active_focus_pane = PaneProjection {
                    compositor_hwnd: pane_hwnd,
                    ..focus_pane
                };
                let ctx = RouteCtx {
                    profile: prof,
                    flat_seats,
                    overlay_open: is_open(idx),
                    is_focus: self.kbm_focus == Some(idx),
                    multi_mouse,
                    focus_cursor,
                    focus_pane: active_focus_pane,
                    idle_pane,
                };
                let devs = RouteDevices {
                    all_pads: &self.scratch_pads,
                    all_pad_wheels: &self.scratch_pad_wheels,
                    all_pad_claim_press: &self.scratch_pad_claim_press,
                    keyboards: &kbm.keyboards,
                    mice: &kbm.mice,
                    pinned_kbs: &self.scratch_pinned_kbs,
                    pinned_mice: &self.scratch_pinned_mice,
                };
                let mut snapshot = route_profile_from(ctx, devs);
                let any_seated_connected = flat_seats
                    .iter()
                    .take(peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE)
                    .any(|&flat| self.scratch_pads.get(flat).is_some_and(|p| p.connected));
                let standby_active = self.standby_latched.get_mut(idx).is_some_and(|latched| {
                    compute_pad_standby(
                        prof,
                        if snapshot.mode == InputMode::Virtual {
                            snapshot.any_pad_connected()
                        } else {
                            any_seated_connected
                        },
                        has_any_physical_pad,
                        self.standby_enabled,
                        latched,
                    )
                });
                if (snapshot.mode == InputMode::Virtual && standby_active)
                    || (snapshot.mode == InputMode::BlockAll
                        && prof.mode != InstanceInputMode::WatchOnly
                        && (standby_active
                            || (any_seated_connected
                                && self.standby_enabled
                                && !prof.pads.is_empty())))
                {
                    snapshot.flags |= INPUT_FLAG_PAD_STANDBY;
                }
                let (mut rm, mut rk) = (false, false);
                if let Some(ov) = self.remote_overlay
                    && ov.instance == idx
                    && snapshot.mode == InputMode::Virtual
                {
                    rm = ov.mouse.active;
                    rk = ov.keyboard.active;
                    merge_overlay_pad(&mut snapshot, &ov);
                    merge_overlay_kbm(&mut snapshot, &ov);
                }
                if is_held(idx) {
                    apply_pad_held(&mut snapshot);
                }
                if inst.has_input_block() {
                    pending_publish.push((idx, snapshot, rm, rk));
                }
            }
            #[cfg(any(windows, unix))]
            drop(kbm_guard);
        }
        for (idx, snapshot, rm, rk) in pending_publish.drain(..) {
            if let Some(block) = instances
                .get_mut(idx)
                .and_then(InputInstance::input_block_mut)
            {
                block.set_remote_kbm(rm, rk);
                block.publish(&snapshot);
                if block.note_pad(&snapshot) {
                    pad_notes_needed.push((idx, snapshot));
                }
            }
        }
        self.scratch_pending_publish = pending_publish;
        if !pad_notes_needed.is_empty() {
            let named = self.pads.readings();
            for (idx, snapshot) in pad_notes_needed {
                let flat_seats = seat_map.get(idx).map(Vec::as_slice).unwrap_or(&[]);
                let names: Vec<String> = flat_seats
                    .iter()
                    .enumerate()
                    .filter_map(|(port, &flat)| {
                        let p = snapshot.pad_at(port).filter(|p| p.connected)?;
                        let name = named
                            .get(flat)
                            .and_then(|r| r.as_ref())
                            .map_or("pad", |r| r.name.as_str());
                        Some(format!(
                            "port {port}={name} (xinput={:?}, hid={:#x}, wgi={:#x})",
                            p.xinput_slot, p.hid_key, p.wgi_id
                        ))
                    })
                    .collect();
                let text = if names.is_empty() && snapshot.is_pad_standby() {
                    "input: this copy's controller moved away; staying in cloaked standby at rest"
                        .into()
                } else if names.is_empty() {
                    "input: this copy's controller(s) went away".into()
                } else {
                    format!("input: this copy's controller(s): {}", names.join(", "))
                };
                if let Some(inst) = instances.get_mut(idx) {
                    inst.send_host_msg(&peerparty_protocol::ipc::HostMsg::Note { text });
                    inst.send_host_msg(&peerparty_protocol::ipc::HostMsg::DevicesChanged);
                }
            }
        }
    }

    /// Writes each copy's block from its assignment (`route`; `open[i]`: copy `i`'s
    /// overlay is open, and has its input; `pads_held[i]`: buttons from an overlay close
    /// or seat swap are still held), and in a split-screen session (`focus: Some(i)`) also
    /// routes combined keyboard and mouse state to the focused pane (a controller player's,
    /// or the keyboard player's: `ANY_KEYBOARD`) while keeping unfocused panes isolated.
    pub fn publish_session<I: InputInstance>(
        &mut self,
        instances: &mut [I],
        (open, pads_held): (&[bool], &[bool]),
        (focus, focus_cursor, focus_pane, pane_hwnds): FocusTarget<'_>,
    ) {
        if !instances.iter().any(|i| i.has_input_block()) {
            return;
        }
        if focus.is_some() {
            self.want_kbm();
        }
        for inst in instances.iter().filter(|i| i.has_input_block()) {
            if let InputAssignment::KeyboardMouse { device_id } = inst.input_assignment()
                && device_id != ANY_KEYBOARD
            {
                self.want_kbm();
                let mouse = self.pairs.get(&device_id).copied().unwrap_or(device_id);
                if let Some((w, h)) = inst.screen_size() {
                    self.with_kbm(|k| k.set_bounds(mouse, w, h));
                }
            }
        }
        let devices = self.devices();
        let is_open = |i: usize| open.get(i).copied().unwrap_or(false);
        let is_held = |i: usize| pads_held.get(i).copied().unwrap_or(false);
        self.kbm_focus = focus.filter(|&f| !is_open(f));
        let focused_kbm = self.kbm_focus.map(|_| devices.combined_kbm(focus_cursor));
        for (idx, inst) in instances.iter_mut().enumerate() {
            let mut snapshot = route(&inst.input_assignment(), is_open(idx), &devices);
            if is_held(idx) {
                apply_pad_held(&mut snapshot);
            }
            let pane_hwnd = pane_hwnd_for(pane_hwnds, idx, focus_pane.compositor_hwnd);
            let idle_pane = PaneProjection {
                compositor_hwnd: pane_hwnd,
                ..Default::default()
            };
            snapshot.pane = idle_pane;
            if let Some((kb, ms)) = focused_kbm
                && focus == Some(idx)
                && matches!(
                    inst.input_assignment(),
                    InputAssignment::Controller { .. }
                        | InputAssignment::KeyboardMouse {
                            device_id: ANY_KEYBOARD
                        }
                )
            {
                snapshot.keyboard = kb;
                snapshot.mouse = ms;
                snapshot.pane = PaneProjection {
                    compositor_hwnd: pane_hwnd,
                    ..focus_pane
                };
            }
            if let Some(block) = inst.input_block_mut() {
                block.publish(&snapshot);
                if block.note_pad(&snapshot) {
                    let (seat_idx, seat_name) = match inst.input_assignment() {
                        InputAssignment::Controller { index } => (
                            Some(index),
                            usize::try_from(index)
                                .ok()
                                .and_then(|i| devices.pad_names.get(i))
                                .and_then(|n| n.as_deref()),
                        ),
                        _ => (None, None),
                    };
                    let text = match (snapshot.pad.connected, seat_idx, seat_name) {
                        (true, Some(seat), Some(name)) => format!(
                            "input: this copy's controller (seat {seat}) is {name} (xinput_slot={:?}, hid_key={:#x})",
                            snapshot.pad.xinput_slot, snapshot.pad.hid_key
                        ),
                        (true, _, _) => format!(
                            "input: this copy's controller connected (xinput_slot={:?}, hid_key={:#x})",
                            snapshot.pad.xinput_slot, snapshot.pad.hid_key
                        ),
                        (false, Some(seat), _) => {
                            format!("input: this copy's controller (seat {seat}) went away")
                        }
                        (false, None, _) => "input: this copy's controller went away".into(),
                    };
                    inst.send_host_msg(&peerparty_protocol::ipc::HostMsg::Note { text });
                    inst.send_host_msg(&peerparty_protocol::ipc::HostMsg::DevicesChanged);
                }
            }
        }
    }
}
