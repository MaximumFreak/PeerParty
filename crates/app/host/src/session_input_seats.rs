use peerparty_protocol::ipc::HostMsg;

use super::*;
use peerparty_display::desktop;
use peerparty_input::pad;
use peerparty_overlay as ui;

impl InputRoutingState {
    /// Whether a mouse click on pane `i` may switch keyboard-and-mouse focus to it.
    /// When a player explicitly chose keyboard and mouse, clicking an explicit
    /// controller player's pane won't steal focus onto it (Ctrl+Alt+1-9 still can).
    #[cfg(test)]
    pub(super) fn click_can_focus(&self, i: usize) -> bool {
        let has_kbm = self
            .profiles
            .iter()
            .any(InstanceInputs::wants_shared_kbm_focus);
        !(has_kbm && self.inputs.get(i).is_some_and(SlotInput::is_controller))
    }

    #[cfg(test)]
    pub(super) fn seat_open(
        &self,
        stagger_total: usize,
        instances: &[InstanceConn],
        has_compositor: bool,
    ) -> Option<Vec<pad::Open>> {
        let mut open = Vec::new();
        self.fill_seat_open_into(stagger_total, instances, has_compositor, &mut open)
            .then_some(open)
    }

    fn fill_seat_open_into(
        &self,
        stagger_total: usize,
        instances: &[InstanceConn],
        has_compositor: bool,
        open: &mut Vec<pad::Open>,
    ) -> bool {
        let total = stagger_total.max(instances.len());
        if !has_compositor || !session_input::seats_held_open(total, &self.profiles) {
            return false;
        }
        let flat_count = self
            .seat_map
            .iter()
            .flat_map(|v| v.iter().copied())
            .max()
            .map_or(0, |m| m + 1)
            .max(total);
        open.clear();
        open.resize(flat_count, pad::Open::No);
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
                if let Some(slot) = open.get_mut(flat) {
                    *slot = state;
                }
            }
        }
        true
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
    pub(super) fn poll_pads(
        &mut self,
        args: session_input::PollPadsArgs<'_>,
    ) -> session_input::PollPadsOutcome {
        let session_input::PollPadsArgs {
            focus,
            stagger_total,
            has_compositor,
            toasts_enabled,
            instances,
            input,
            pads_out,
        } = args;
        let mut open_buf = std::mem::take(&mut self.open_buf);
        let has_open =
            self.fill_seat_open_into(stagger_total, instances, has_compositor, &mut open_buf);
        let dev_changed = input.take_device_changed();
        let pads = input.pads();
        if dev_changed {
            pads.wake_xinput();
        }
        if has_open {
            pads.set_open_slice(&open_buf);
        }
        self.open_buf = open_buf;
        let all = pads.poll();
        let seated = std::mem::take(&mut pads.newly_seated);
        let confirmed = std::mem::take(&mut pads.newly_confirmed);
        let notes = std::mem::take(&mut pads.notes);
        pads_out.all = all;
        pads_out.per.clone_from(&pads.per);
        pads_out.spare = pads.spare;
        pads_out.homes = std::mem::take(&mut pads.homes);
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
            if let Some(inst) = instances.get(to) {
                if inst.first_state {
                    peerparty_rt::logging::note_for_slot(inst.pid, Some(inst.spec.slot), &text);
                } else {
                    inst.send(&HostMsg::Note { text });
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
                    if inst.first_state {
                        peerparty_rt::logging::note_for_slot(inst.pid, Some(inst.spec.slot), &text);
                    } else {
                        inst.send(&HostMsg::Note { text });
                    }
                }
            }
            if let Some(p) = product
                && toasts_enabled
            {
                seat_toasts.push((inst_idx, p));
            }
        }
        if let Some(cur) = instances.get(focus) {
            for text in notes {
                if cur.first_state {
                    peerparty_rt::logging::note_for_slot(cur.pid, Some(cur.spec.slot), &text);
                } else {
                    cur.send(&HostMsg::Note { text });
                }
            }
        }
        session_input::PollPadsOutcome {
            view_changed,
            seat_toasts,
        }
    }

    /// A split-screen session: a player with no controller yet who presses keys and
    /// mouse buttons in their pane (while it has the focus) plays with the keyboard and
    /// mouse, so a controller used next goes to another player first (`seat_open`).
    /// Clicks or keypresses aimed at a Win32 startup dialog (e.g. safe-mode / optimal
    /// settings prompts) are ignored so dismissing a prompt never claims keyboard play.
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
            if let Some(flag) = self.kbm_player.get_mut(f) {
                *flag = true;
            }
            let text = format!(
                "input: player {} plays with the keyboard and mouse ({} keys, {} total presses in their pane, no controller of theirs used yet): a controller used next goes to another player first",
                f + 1,
                self.kbm_seen.key_count,
                self.kbm_seen.count
            );
            if let Some(inst) = instances.get(f) {
                inst.send(&HostMsg::Note { text });
            }
            if let Some(ports) = self.seat_map.get(f) {
                for &flat in ports {
                    if let Some((to_flat, pad_name)) = input.pads().migrate_tentative(flat) {
                        let (to_inst, _) =
                            self.instance_for_flat_seat(to_flat).unwrap_or((to_flat, 0));
                        let msg = format!(
                            "input: player {} started on keyboard and mouse; handed untouched controller {pad_name} to player {}",
                            f + 1,
                            to_inst + 1
                        );
                        if let Some(inst) = instances.get(f) {
                            inst.send(&HostMsg::Note { text: msg.clone() });
                        }
                        if to_inst != f
                            && let Some(other) = instances.get(to_inst)
                        {
                            other.send(&HostMsg::Note { text: msg });
                        }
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
            instances.get(k).is_some_and(|inst| !inst.is_gone())
                && self.seat_map.get(k).is_some_and(|p| !p.is_empty())
        };
        let pad_players = (0..n).filter(|&k| takes_pad(k)).count();
        let players = (0..n)
            .map(|k| {
                let ports = self.seat_map.get(k).map(Vec::as_slice).unwrap_or(&[]);
                let mut seated_count = 0usize;
                let mut first_seated = None;
                for &flat in ports {
                    if let Some(s) = info.get(flat).and_then(Option::as_ref) {
                        if first_seated.is_none() {
                            first_seated = Some(s);
                        }
                        seated_count += 1;
                    }
                }
                let prof = self.profiles.get(k);
                let detail = if instances.get(k).is_none_or(InstanceConn::is_gone) {
                    peerparty_rt::t!("overlay.seat_gone").to_string()
                } else if prof.is_some_and(InstanceInputs::has_pinned_kbm) {
                    let mut detail = String::new();
                    let mut push_part = |part: &str| {
                        if !detail.is_empty() {
                            detail.push_str(" + ");
                        }
                        detail.push_str(part);
                    };
                    if let Some(p) = prof {
                        match p.keyboard {
                            KbmDeviceBinding::Pinned(_) => push_part("KB"),
                            KbmDeviceBinding::Shared => push_part("Shared KB"),
                            KbmDeviceBinding::None => {}
                        }
                        match p.mouse {
                            KbmDeviceBinding::Pinned(_) => push_part("Mouse"),
                            KbmDeviceBinding::Shared => push_part("Shared Mouse"),
                            KbmDeviceBinding::None => {}
                        }
                    }
                    if seated_count > 0 {
                        if !detail.is_empty() {
                            detail.push_str(" + ");
                        }
                        let _ = std::fmt::Write::write_fmt(
                            &mut detail,
                            format_args!(
                                "{seated_count} pad{}",
                                if seated_count == 1 { "" } else { "s" }
                            ),
                        );
                    }
                    if detail.is_empty() {
                        peerparty_rt::t!("overlay.seat_kbm").to_string()
                    } else {
                        detail
                    }
                } else if ports.is_empty() {
                    peerparty_rt::t!("overlay.seat_kbm").to_string()
                } else if ports.len() > 1 {
                    if seated_count == 0 {
                        format!("{} pad ports (waiting)", ports.len())
                    } else {
                        let mut detail = String::new();
                        let _ = std::fmt::Write::write_fmt(
                            &mut detail,
                            format_args!("{seated_count} / {} pads (", ports.len()),
                        );
                        let mut first = true;
                        for &flat in ports {
                            if let Some(s) = info.get(flat).and_then(Option::as_ref) {
                                if !first {
                                    detail.push_str(", ");
                                }
                                first = false;
                                detail.push_str(style_word(s.style));
                            }
                        }
                        detail.push(')');
                        detail
                    }
                } else {
                    match first_seated {
                        Some(s) if s.here => {
                            peerparty_rt::t!("overlay.seat_pad", kind = style_word(s.style))
                        }
                        Some(s) => {
                            peerparty_rt::t!("overlay.seat_away", kind = style_word(s.style))
                        }
                        None if self.kbm_player.get(k) == Some(&true) => {
                            peerparty_rt::t!("overlay.seat_later").to_string()
                        }
                        None => peerparty_rt::t!("overlay.seat_none").to_string(),
                    }
                };
                let can_add_pad = instances.get(k).is_some_and(|inst| !inst.is_gone())
                    && ports.len() < peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE;
                ui::PlayerSeat {
                    detail,
                    can_swap: takes_pad(k) && pad_players > 1,
                    can_free: takes_pad(k) && seated_count > 0,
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
            instances.get(j).is_some_and(|inst| !inst.is_gone())
                && self.seat_map.get(j).is_some_and(|p| !p.is_empty())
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
            if let Some(inst) = instances.get(j) {
                inst.send(&HostMsg::Note { text: text.clone() });
            }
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
        if let Some(ports) = self.seat_map.get(k) {
            for &flat in ports {
                input.pads().free(flat);
            }
        }
        let text = format!(
            "input: player {}'s controller let go (asked from player {}'s overlay): the next controller used takes their seat",
            k + 1,
            asked_by + 1
        );
        if let Some(inst) = instances.get(k) {
            inst.send(&HostMsg::Note { text });
        }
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
            .filter(|&j| instances.get(j).is_some_and(|inst| !inst.is_gone()))
            .map(Some)
            .collect();
        opts.push(None);
        let cur = if *self.kbm_off { None } else { Some(focus) };
        let at = opts.iter().position(|&o| o == cur).unwrap_or(0) as i32;
        let idx = (at + d).rem_euclid(opts.len() as i32) as usize;
        match opts.get(idx).copied().flatten() {
            Some(j) => {
                self.kbm_off.set(false);
                let text = format!(
                    "input: the keyboard and mouse go to player {} (from the overlay)",
                    j + 1
                );
                if let Some(inst) = instances.get(j) {
                    inst.send(&HostMsg::Note { text });
                }
                Some(j)
            }
            None => {
                self.kbm_off.set(true);
                if let Some(inst) = instances.get(focus) {
                    inst.send(&HostMsg::Note {
                        text: "input: keyboard and mouse to games turned off (controllers only, from the overlay)".into(),
                    });
                }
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

    /// Visits flat controller seats belonging to running panes hosted on `target_mon`.
    pub(super) fn for_each_seat_on_monitor(
        &self,
        target_mon: usize,
        instances: &[InstanceConn],
        compositor: Option<&CompositorWindow>,
        mut f: impl FnMut(usize),
    ) {
        for (i, inst) in instances.iter().enumerate() {
            if inst.is_gone() {
                continue;
            }
            let on_mon = compositor.is_none_or(|c| c.pane_monitor(i) == target_mon);
            if !on_mon {
                continue;
            }
            if let Some(ports) = self.seat_map.get(i) {
                for &seat in ports {
                    f(seat);
                }
            } else if let InputAssignment::Controller { index } = inst.spec.input_assignment
                && let Ok(k) = usize::try_from(index)
            {
                f(k);
            }
        }
    }
}
