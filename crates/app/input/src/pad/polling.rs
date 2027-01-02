use std::sync::atomic::Ordering;
use std::time::Instant;

use super::hid::*;
use super::seats::*;
use super::*;

impl Pads {
    /// Polls all connected XInput, HID/evdev, and WGI controllers, updates seat assignments,
    /// and returns the combined button bitmask across all active devices.
    pub fn poll(&mut self) -> u32 {
        self.tick_rumble();
        self.polls += 1;
        self.homes.clear();
        self.newly_seated.clear();
        self.newly_confirmed.clear();
        let now = Instant::now();
        let scan_idle = self.scanner.is_idle();
        #[cfg(windows)]
        {
            let gen_now = WIN_HOTPLUG_GEN.load(Ordering::Acquire);
            if gen_now != self.win_hotplug_gen {
                self.win_hotplug_gen = gen_now;
                self.hotplug_dirty.store(true, Ordering::Release);
            }
        }
        let hotplug = scan_idle && self.hotplug_dirty.swap(false, Ordering::AcqRel);
        let fallback_interval = if self.hotplug_active() {
            Duration::from_secs(30)
        } else {
            Duration::from_secs(3)
        };
        if scan_idle
            && (hotplug
                || self
                    .last_scan
                    .is_none_or(|t| now.saturating_duration_since(t) > fallback_interval))
        {
            self.last_scan = Some(now);
            self.trigger_scan();
        }
        let mut live = std::mem::take(&mut self.live_buf);
        live.clear();
        let mut x_skipped = false;
        if let Some(get) = self.xinput {
            for pad in 0..4u32 {
                let i = pad as usize;
                let connected = self.connected.get(i).copied().unwrap_or(false);
                let backed_off =
                    self.tried.get(i).and_then(Option::as_ref).is_some_and(|t| {
                        now.saturating_duration_since(*t) < Duration::from_secs(2)
                    });
                if !connected && backed_off {
                    x_skipped = true;
                    continue;
                }
                self.poll_xinput_slot(get, pad, &mut live);
            }
        }
        if let Some(snap) = self.wgi.snapshot_if_changed(&mut self.wgi_gen) {
            self.wgi_snap = snap;
        }
        // Probe backed-off XInput slots immediately if WGI sees more pads than XInput.
        if let Some(get) = self.xinput
            && x_skipped
            && self.wgi_snap.len() > self.connected.iter().filter(|&&c| c).count()
        {
            for pad in 0..4u32 {
                let i = pad as usize;
                if !self.connected.get(i).copied().unwrap_or(false)
                    && self.tried.get(i).is_some_and(Option::is_some)
                {
                    if let Some(slot) = self.tried.get_mut(i) {
                        *slot = None;
                    }
                    self.poll_xinput_slot(get, pad, &mut live);
                }
            }
        }
        #[cfg(windows)]
        self.correlate_xinput_hid();
        {
            let mut hid = self.hid.lock();
            let before_len = hid.len();
            hid.retain(|h| h.alive.load(Ordering::Acquire));
            if hid.len() != before_len {
                self.hid_gen.fetch_add(1, Ordering::Release);
            }
            #[cfg(target_os = "linux")]
            if let Some(ref last_path) = self.hid_last_active
                && !hid.iter().any(|h| h.path == *last_path)
            {
                self.hid_last_active = None;
            }
            let mut gen_now = self.hid_gen.load(Ordering::Acquire);
            if self.hid_meta_gen != gen_now || self.hid_meta.len() != hid.len() {
                if self.hid_meta.len() != hid.len() {
                    gen_now = self.hid_gen.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
                }
                self.hid_meta.clear();
                for h in hid.iter() {
                    let hk = if cfg!(windows) { h.key(&hid) } else { 0 };
                    self.hid_meta
                        .push((device_seat(h, &hid), hid_pin_key(h, &hid), hk));
                }
                Self::rebuild_hid_indices(
                    &self.hid_meta,
                    &mut self.hid_path_idx,
                    &mut self.hid_serial_idx,
                );
                self.hid_meta_gen = gen_now;
                self.hid_meta_sig = gen_now;
            }
            let seq_now = input_seq();
            let skip_lock = seq_now == self.last_hid_input_seq
                && gen_now == self.last_hid_meta_gen
                && self.hid_states.len() == hid.len();
            if skip_lock {
                for ((h, snap), (id, pin_key, _)) in hid
                    .iter_mut()
                    .zip(self.hid_states.iter())
                    .zip(self.hid_meta.iter())
                {
                    push_hid_live(h, id, *pin_key, snap.state, &mut live);
                }
            } else {
                self.hid_states.clear();
                let mut hid_active_sig = 0u64;
                for (h, (id, pin_key, _)) in hid.iter_mut().zip(self.hid_meta.iter()) {
                    let s = *h.state.lock();
                    self.hid_states.push(HidSnap {
                        vid: h.vid,
                        pid: h.pid,
                        style: h.style,
                        kind: h.kind,
                        state: s,
                    });
                    if s.in_use() {
                        hid_active_sig = hid_active_sig.wrapping_add(
                            pin_key
                                .wrapping_add(1)
                                .rotate_left(13)
                                .wrapping_mul(0x9E37_79B9_7F4A_7C15),
                        );
                    }
                    #[cfg(target_os = "linux")]
                    if h.ff.is_some()
                        && s.in_use()
                        && self.hid_last_active.as_deref() != Some(h.path.as_str())
                    {
                        self.hid_last_active = Some(h.path.clone());
                    }
                    push_hid_live(h, id, *pin_key, s, &mut live);
                }
                self.hid_active_sig = hid_active_sig;
                self.last_hid_input_seq = seq_now;
                self.last_hid_meta_gen = gen_now;
            }
        }
        self.poll_wgi_overflow(&mut live);
        self.place(&live);
        self.expire_claim_presses(&live);
        self.per.clear();
        self.per.resize(self.seats.len(), 0);
        self.spare = 0;
        let mut all = 0u32;
        let mut ry_peak = 0.0f32;
        let mut lt_max = 0.0f32;
        let mut rt_max = 0.0f32;
        let prev_dirs = self.last_buttons & (UP | DOWN | LEFT | RIGHT);
        let prev_ry_active = self.right_stick_y.abs() > 0.35;
        let prev_lt = self.triggers & TRIG_LT != 0;
        let prev_rt = self.triggers & TRIG_RT != 0;
        let has_twins = self.known.iter().any(|k| k.twin_of.is_some());
        for l in &live {
            let b = l.state.buttons | l.dir;
            all |= b;
            if l.state.ry.abs() > 0.25 && l.state.ry.abs() > ry_peak.abs() {
                ry_peak = l.state.ry;
            }
            lt_max = lt_max.max(l.state.lt);
            rt_max = rt_max.max(l.state.rt);
            let fresh_input = (l.state.buttons & !self.last_buttons) != 0
                || (l.dir & !prev_dirs) != 0
                || (l.state.ry.abs() > 0.35 && !prev_ry_active)
                || (l.state.lt > 0.55 && !prev_lt)
                || (l.state.rt > 0.55 && !prev_rt);
            if fresh_input {
                self.style = l.style;
            }
            let twin = has_twins
                && self
                    .known
                    .iter()
                    .any(|k| k.id.same(&l.id) && k.twin_of.is_some());
            let seat = self.seat_of(&l.id);
            match seat {
                Some(k) => {
                    if let Some(slot) = self.per.get_mut(k) {
                        *slot = b;
                    }
                }
                None if !twin && l.state.in_use() => self.spare |= b,
                None => {}
            }
            // A twin's Home is its pad's, which has one of its own.
            if l.home && !twin {
                self.homes.push((seat, l.name.to_string()));
            }
        }
        self.right_stick_y = ry_peak;
        let lt_down = if self.triggers & TRIG_LT != 0 {
            lt_max > 0.30
        } else {
            lt_max > 0.55
        };
        let rt_down = if self.triggers & TRIG_RT != 0 {
            rt_max > 0.30
        } else {
            rt_max > 0.55
        };
        self.triggers = (if lt_down { TRIG_LT } else { 0 }) | (if rt_down { TRIG_RT } else { 0 });
        self.last_buttons = all;
        live.clear();
        self.live_buf = live;
        all
    }

    /// Reads one XInput slot (`0..3`), updating cached slot state and appending to `live`.
    pub(super) fn poll_xinput_slot(&mut self, get: GetStateFn, pad: u32, live: &mut Vec<Live>) {
        let i = pad as usize;
        let mut s = [0u8; STATE_LEN];
        // SAFETY: `get` is a loaded `XInputGetState` pointer and `s` is a valid `STATE_LEN`-byte output buffer.
        let rc = unsafe { get(pad, &mut s) };
        let ok = rc == 0;
        if let Some(slot) = self.connected.get_mut(i) {
            *slot = ok;
        }
        if !ok {
            if let Some(slot) = self.tried.get_mut(i) {
                *slot = Some(Instant::now());
            }
            #[cfg(windows)]
            if self.x_last_active == Some(pad) {
                self.x_last_active = None;
            }
            if let Some(slot) = self.x_home.get_mut(i) {
                *slot = true;
            }
            if let Some(slot) = self.x_stick.get_mut(i) {
                *slot = 0;
            }
            if let Some(slot) = self.x_state.get_mut(i) {
                *slot = State::default();
            }
            if let Some(slot) = self.x_raw.get_mut(i) {
                *slot = [0; 12];
            }
            if let Some(slot) = self.x_products.get_mut(i) {
                *slot = None;
            }
            if let Some(slot) = self.x_ids.get_mut(i) {
                *slot = None;
            }
            if let Some(slot) = self.x_hid_keys.get_mut(i) {
                *slot = 0;
            }
            if let Some(slot) = self.x_hid_locked.get_mut(i) {
                *slot = false;
            }
            return;
        }
        let b = from_xinput(&s);
        #[cfg(windows)]
        if b.in_use() {
            self.x_last_active = Some(pad);
        }
        if let Some(slot) = self.x_state.get_mut(i) {
            *slot = b;
        }
        if let (Some(dst), Some(src)) = (self.x_raw.get_mut(i), s.get(4..16)) {
            dst.copy_from_slice(src);
        }
        let home = b.buttons & HOME != 0;
        let prev_home = self.x_home.get(i).copied().unwrap_or(false);
        let pressed = home && !prev_home;
        if let Some(slot) = self.x_home.get_mut(i) {
            *slot = home;
        }
        let dir = if let Some(slot) = self.x_stick.get_mut(i) {
            *slot = b.stick(*slot);
            *slot
        } else {
            0
        };
        let name = self
            .x_names
            .get(i)
            .map(Arc::clone)
            .unwrap_or_else(|| Arc::from(format!("XInput slot {pad}")));
        live.push(Live {
            id: Seat::XInput(pad),
            pin: DevicePin::XInput(pad),
            name,
            style: Style::Xbox,
            kind: DeviceKind::Gamepad,
            state: b,
            dir,
            home: pressed,
        });
    }

    /// Pairs each connected XInput slot `0..3` with its `&IG_` HID device's instance key so
    /// Raw Input, direct HID, and DirectInput in split-screen copies keep this copy's own
    /// Xbox controller and isolate other players' controllers.
    #[cfg(windows)]
    pub(super) fn correlate_xinput_hid(&mut self) {
        let mut any_disconnected = false;
        for i in 0..4 {
            if !self.connected.get(i).copied().unwrap_or(false) {
                let had_key = self.x_hid_keys.get(i).copied().unwrap_or(0) != 0;
                if had_key {
                    clear_claim_press_for_slot(&self.seats, &mut self.claim_press, i as u32);
                }
                any_disconnected |= had_key || self.x_hid_locked.get(i).copied().unwrap_or(false);
                if let (Some(k), Some(l)) =
                    (self.x_hid_keys.get_mut(i), self.x_hid_locked.get_mut(i))
                {
                    (*k, *l) = (0, false);
                }
            }
        }
        let sync_gen = (
            WIN_HOTPLUG_GEN.load(Ordering::Acquire),
            self.hid_gen.load(Ordering::Acquire),
        );
        let all_locked = (0..4).all(|i| {
            !self.connected.get(i).copied().unwrap_or(false)
                || (self.x_hid_locked.get(i).copied().unwrap_or(false)
                    && self.x_hid_keys.get(i).copied().unwrap_or(0) != 0)
        });
        if all_locked && !any_disconnected && sync_gen == self.x_ig_sync_gen {
            return;
        }
        self.x_ig_sync_gen = sync_gen;
        let mut ig = self.x_ig.lock();
        ig.retain(|h| h.alive.load(Ordering::Relaxed));
        for i in 0..4 {
            let conn = self.connected.get(i).copied().unwrap_or(false);
            let key = self.x_hid_keys.get(i).copied().unwrap_or(0);
            if conn && key != 0 && !ig.iter().any(|h| h.inst_key == key) {
                clear_claim_press_for_slot(&self.seats, &mut self.claim_press, i as u32);
                if let (Some(k), Some(l)) =
                    (self.x_hid_keys.get_mut(i), self.x_hid_locked.get_mut(i))
                {
                    (*k, *l) = (0, false);
                }
            }
        }
        let needs_work = (0..4).any(|i| {
            self.connected.get(i).copied().unwrap_or(false)
                && (!self.x_hid_locked.get(i).copied().unwrap_or(false)
                    || self.x_hid_keys.get(i).copied().unwrap_or(0) == 0)
        });
        if ig.is_empty() || !needs_work {
            return;
        }
        let mut snap = std::mem::take(&mut self.ig_snap);
        snap.clear();
        snap.extend(
            ig.iter()
                .filter(|h| h.inst_key != 0)
                .map(|h| (h.vid, h.pid, h.ig_index, h.inst_key, *h.state.lock())),
        );
        drop(ig);
        if snap.is_empty() {
            self.ig_snap = snap;
            return;
        }
        // Ensure VID/PID metadata is cached for connected unlocked slots so both live
        // matching and unique-device lock checks see identical-controller siblings.
        for i in 0..4 {
            if self.connected.get(i).copied().unwrap_or(false)
                && !self.x_hid_locked.get(i).copied().unwrap_or(false)
                && let Some(slot) = self.x_ids.get_mut(i)
            {
                let _ = slot.get_or_insert_with(|| xinput_ids(i as u32).unwrap_or((0, 0)));
            }
        }
        // 1. Live-input correlation: if an unlocked XInput slot is active and exactly one
        // unlocked `&IG_` HID device currently reports the same state, lock that pairing.
        for i in 0..4 {
            if !self.connected.get(i).copied().unwrap_or(false)
                || self.x_hid_locked.get(i).copied().unwrap_or(false)
                || !self.x_state.get(i).copied().is_some_and(State::in_use)
            {
                continue;
            }
            let Some(xs) = self.x_state.get(i).copied() else {
                continue;
            };
            let ids = self.x_ids.get(i).copied().flatten().unwrap_or((0, 0));
            let locked_elsewhere = |key: u64| {
                (0..4).any(|j| {
                    j != i
                        && self.x_hid_locked.get(j).copied().unwrap_or(false)
                        && self.x_hid_keys.get(j).copied().unwrap_or(0) == key
                })
            };
            // Prefer candidates matching this slot's VID/PID when present in `snap`; fall
            // back to all unlocked `&IG_` devices when a wireless receiver reports a
            // different PID via XInput vs HID.
            let filter_by_ids = ids != (0, 0)
                && snap
                    .iter()
                    .any(|&(v, p, _, k, _)| (v, p) == ids && !locked_elsewhere(k));
            let mut unique: Option<(u16, u16, u64)> = None;
            let mut match_count = 0usize;
            for &(vid, pid, _, key, st) in &snap {
                if locked_elsewhere(key) || (filter_by_ids && (vid, pid) != ids) {
                    continue;
                }
                if state_alike(st, xs) {
                    match_count += 1;
                    if match_count == 1 {
                        unique = Some((vid, pid, key));
                    } else {
                        unique = None;
                        break;
                    }
                }
            }
            if let Some((vid, pid, key)) = unique {
                for j in 0..4 {
                    if j != i
                        && self.x_hid_keys.get(j).copied().unwrap_or(0) == key
                        && !self.x_hid_locked.get(j).copied().unwrap_or(false)
                    {
                        if let Some(slot) = self.x_hid_keys.get_mut(j) {
                            *slot = 0;
                        }
                        clear_claim_press_for_slot(&self.seats, &mut self.claim_press, j as u32);
                    }
                }
                let changed = self.x_hid_keys.get(i).copied().unwrap_or(0) != key;
                if let Some(slot) = self.x_hid_keys.get_mut(i) {
                    *slot = key;
                }
                if let Some(slot) = self.x_hid_locked.get_mut(i) {
                    *slot = true;
                }
                if changed {
                    clear_claim_press_for_slot(&self.seats, &mut self.claim_press, i as u32);
                    if let Some(slot) = self.x_products.get_mut(i) {
                        *slot = None;
                    }
                    self.notes.push(format!("input: XInput slot {i} matched to HID {:04x}:{:04x} (hid_key={key:#x}) by live input", vid, pid));
                }
            }
        }
        // 2. Boot-time / reconnect assignment for slots without a key yet: lock only when
        // `(vid, pid)` is unambiguous (every other matching `&IG_` device is already locked
        // and no sibling unlocked slot shares the same `(vid, pid)`); identical pads stay
        // tentative until live input verifies so a swap can cleanly reassign both slots.
        for i in 0..4 {
            if !self.connected.get(i).copied().unwrap_or(false)
                || self.x_hid_keys.get(i).copied().unwrap_or(0) != 0
            {
                continue;
            }
            let ids = if let Some(slot) = self.x_ids.get_mut(i) {
                *slot.get_or_insert_with(|| xinput_ids(i as u32).unwrap_or((0, 0)))
            } else {
                (0, 0)
            };
            let claimed = |key: u64| self.x_hid_keys.contains(&key);
            let locked_elsewhere = |key: u64| {
                (0..4).any(|j| {
                    j != i
                        && self.x_hid_locked.get(j).copied().unwrap_or(false)
                        && self.x_hid_keys.get(j).copied().unwrap_or(0) == key
                })
            };
            let mut first = None;
            let mut by_idx = None;
            let mut count = 0usize;
            for m in &snap {
                let ok = !claimed(m.3) && (ids == (0, 0) || (m.0, m.1) == ids);
                if !ok {
                    continue;
                }
                count += 1;
                if first.is_none() {
                    first = Some(m);
                }
                if by_idx.is_none() && m.2 == Some(i as u8) {
                    by_idx = Some(m);
                }
            }
            let picked = match (count, first) {
                (1, Some(only)) => {
                    let all_other_same_ids_locked = ids != (0, 0)
                        && snap
                            .iter()
                            .filter(|(v, p, _, k, _)| (*v, *p) == ids && *k != only.3)
                            .all(|(_, _, _, k, _)| locked_elsewhere(*k));
                    let other_unlocked_same_ids = (0..4).any(|j| {
                        j != i
                            && self.connected.get(j).copied().unwrap_or(false)
                            && !self.x_hid_locked.get(j).copied().unwrap_or(false)
                            && self.x_ids.get(j).copied().flatten() == Some(ids)
                    });
                    Some((only, all_other_same_ids_locked && !other_unlocked_same_ids))
                }
                (n, Some(first)) if n > 1 => Some((
                    match by_idx {
                        Some(m) => m,
                        None => first,
                    },
                    false,
                )),
                _ => None,
            };
            if let Some((m, locked)) = picked {
                clear_claim_press_for_slot(&self.seats, &mut self.claim_press, i as u32);
                if let Some(slot) = self.x_hid_keys.get_mut(i) {
                    *slot = m.3;
                }
                if let Some(slot) = self.x_hid_locked.get_mut(i) {
                    *slot = locked;
                }
                if let Some(slot) = self.x_products.get_mut(i) {
                    *slot = None;
                }
                self.notes.push(format!(
                    "input: XInput slot {i} paired with HID {:04x}:{:04x} (hid_key={:#x}, {})",
                    m.0,
                    m.1,
                    m.3,
                    if locked {
                        "unique device"
                    } else {
                        "tentative until pressed"
                    }
                ));
            }
        }
        snap.clear();
        self.ig_snap = snap;
    }
}

impl Pads {
    /// Each seat's controller as the last poll read it: None for a seat with none, or
    /// whose controller is away now. A seat isn't handed to another controller while
    /// one is open (`free_seat`), so a copy given seat 0 doesn't get the next player's.
    pub fn readings(&self) -> Vec<Option<Reading>> {
        let mut out = Vec::with_capacity(self.seats.len());
        self.fill_readings(&mut out, true);
        out
    }

    /// Reuses `out` to populate current per-seat readings without heap allocations when
    /// `with_names` is `false` (hot-path 60-250 Hz publishing).
    pub fn fill_readings(&self, out: &mut Vec<Option<Reading>>, with_names: bool) {
        let mut hid_guard = None;
        let hid_gen_ok = self.hid_meta_gen == self.hid_gen.load(Ordering::Acquire)
            && self.hid_states.len() == self.hid_meta.len();
        out.clear();
        for (k, seat) in self.seats.iter().enumerate() {
            let claim_press = self.claim_press.get(k).is_some_and(Option::is_some);
            let reading = match seat.as_ref() {
                None => None,
                Some(Seat::XInput(slot)) => {
                    let i = *slot as usize;
                    let wgi_id = if self.wgi_snap.is_empty() {
                        0
                    } else {
                        self.known
                            .iter()
                            .find_map(|k| match (&k.id, &k.twin_of) {
                                (Seat::Wgi(wid), Some(Seat::XInput(s))) if s == slot => Some(*wid),
                                _ => None,
                            })
                            .unwrap_or(0)
                    };
                    let connected = self.connected.get(i).copied().unwrap_or(false);
                    let state = self.x_state.get(i).copied().unwrap_or_default();
                    let raw = self.x_raw.get(i).copied().unwrap_or([0; 12]);
                    let hid_key = self.x_hid_keys.get(i).copied().unwrap_or(0);
                    (self.xinput.is_some() && connected).then(|| Reading {
                        name: if with_names {
                            format!("XInput slot {slot}")
                        } else {
                            String::new()
                        },
                        style: Style::Xbox,
                        kind: DeviceKind::Gamepad,
                        state,
                        xinput: Some((*slot, raw)),
                        hid_key,
                        wgi_id,
                        claim_press,
                    })
                }
                Some(Seat::Wgi(id)) => self
                    .wgi_snap
                    .iter()
                    .enumerate()
                    .find(|(_, w)| w.id == *id)
                    .map(|(idx, w)| Reading {
                        name: if !with_names {
                            String::new()
                        } else if w.vid != 0 || w.pid != 0 {
                            format!("WGI {:04x}:{:04x} #{}", w.vid, w.pid, idx + 1)
                        } else {
                            format!("WGI gamepad #{}", idx + 1)
                        },
                        style: Style::Xbox,
                        kind: DeviceKind::Gamepad,
                        state: w.state,
                        xinput: None,
                        hid_key: 0,
                        wgi_id: w.id,
                        claim_press,
                    }),
                Some(s @ Seat::Device { .. }) if hid_gen_ok => {
                    self.hid_snapshot_reading(s, with_names, claim_press)
                }
                Some(s @ Seat::Device { .. }) => {
                    let hid = hid_guard.get_or_insert_with(|| self.hid.lock());
                    hid_reading_locked(hid, &self.hid_meta, s, with_names, claim_press)
                }
            };
            out.push(reading);
        }
        if out.len() > 1 {
            unique_keys(out);
        }
    }

    /// Whether the first HID scan is done, so `found` names every controller there is.
    pub fn scanned(&self) -> bool {
        self.scanned.load(Ordering::Acquire)
    }

    /// The controllers the last poll read, by name ("XInput slot 0", "HID 054c:0ce6"),
    /// for the game's log.
    pub fn found(&self) -> Vec<String> {
        let mut out: Vec<String> = (0..4)
            .filter(|&i| self.xinput.is_some() && self.connected.get(i).copied().unwrap_or(false))
            .map(|i| format!("XInput slot {i}"))
            .collect();
        let x_count = out.len();
        for h in self
            .hid
            .lock()
            .iter()
            .filter(|h| h.alive.load(Ordering::Relaxed))
        {
            out.push(format!("HID {:04x}:{:04x}", h.vid, h.pid));
        }
        if self.wgi_snap.len() > x_count {
            for (idx, w) in self.wgi_snap.iter().enumerate().skip(x_count) {
                out.push(format!("WGI {:04x}:{:04x} #{}", w.vid, w.pid, idx + 1));
            }
        }
        out
    }

    /// Live connected controllers, wheels, and sticks for the launcher UI device picker.
    pub fn device_list(&mut self) -> Vec<DeviceInfo> {
        self.device_list_for_ui(false)
    }

    /// Lightweight zero-allocation fingerprint of the fields that determine `device_list()`,
    /// or `None` if a connected XInput slot has not yet lazily resolved its product name.
    pub(super) fn device_list_signature(&self) -> Option<u64> {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        let mut x_count = 0usize;
        let mut any_x_active = false;
        if self.xinput.is_some() {
            for slot in 0..4u32 {
                let i = slot as usize;
                if !self.connected.get(i).copied().unwrap_or(false) {
                    continue;
                }
                let product = self.x_products.get(i)?.as_deref()?;
                x_count += 1;
                let active = self.x_state.get(i).copied().is_some_and(State::in_use);
                any_x_active |= active;
                (0u8, slot, product, active).hash(&mut h);
            }
        }
        {
            let use_cached = self.hid_meta_gen == self.hid_gen.load(Ordering::Acquire)
                && self.hid_states.len() == self.hid_meta.len();
            let hid = self.hid.lock();
            for (idx, d) in hid.iter().enumerate() {
                if !d.alive.load(Ordering::Relaxed) {
                    continue;
                }
                let active = (use_cached && hid.len() == self.hid_states.len())
                    .then(|| self.hid_states.get(idx))
                    .flatten()
                    .map_or_else(|| d.state.lock().in_use(), |s| s.state.in_use());
                (
                    1u8,
                    Arc::as_ptr(&d.alive) as usize,
                    d.vid,
                    d.pid,
                    d.product.as_str(),
                    std::mem::discriminant(&d.style),
                    std::mem::discriminant(&d.kind),
                    active,
                )
                    .hash(&mut h);
            }
        }
        let wgi_overflow = self.wgi_snap.len() > x_count;
        (2u8, wgi_overflow, any_x_active, self.wgi_snap.len()).hash(&mut h);
        if wgi_overflow {
            for (idx, w) in self.wgi_snap.iter().enumerate() {
                let active = w.state.in_use();
                let twin = self
                    .known
                    .iter()
                    .any(|k| k.id == Seat::Wgi(w.id) && matches!(k.twin_of, Some(Seat::XInput(_))));
                if !twin && (idx >= x_count || (active && !any_x_active)) {
                    (3u8, idx, w.id, &*w.product, active).hash(&mut h);
                }
            }
        }
        Some(h.finish())
    }

    /// Live connected controllers, wheels, and sticks for UI device pickers. When
    /// `ignore_nav` is `true`, D-pad and Left Stick movement do not mark `active` so
    /// controller UI navigation doesn't flash the device green.
    pub fn device_list_for_ui(&mut self, ignore_nav: bool) -> Vec<DeviceInfo> {
        let is_active = |s: &State| !ignore_nav && s.in_use() || ignore_nav && s.in_use_non_nav();
        let mut out = Vec::new();
        let mut x_count = 0usize;
        let mut any_x_active = false;
        if self.xinput.is_some() {
            for slot in 0..4u32 {
                let i = slot as usize;
                if !self.connected.get(i).copied().unwrap_or(false) {
                    continue;
                }
                x_count += 1;
                let active = self.x_state.get(i).is_some_and(is_active);
                any_x_active |= active;
                if self.x_products.get(i).is_some_and(Option::is_none) {
                    #[cfg(windows)]
                    let resolved = self.xinput_slot_product(slot);
                    #[cfg(not(windows))]
                    let resolved = String::new();
                    if let Some(prod) = self.x_products.get_mut(i) {
                        *prod = Some(resolved);
                    }
                }
                let product = self
                    .x_products
                    .get(i)
                    .and_then(Option::as_deref)
                    .unwrap_or("");
                out.push(DeviceInfo {
                    id: DevicePin::XInput(slot).to_token(),
                    label: friendly_name_for(product, Style::Xbox, DeviceKind::Gamepad),
                    badge: format!("XInput {}", slot + 1),
                    kind: DeviceKind::Gamepad,
                    style: Style::Xbox,
                    active,
                });
            }
        }
        {
            let hid = self.hid.lock();
            for h in hid.iter().filter(|h| h.alive.load(Ordering::Relaxed)) {
                let state = *h.state.lock();
                let pin = DevicePin::Hid(hid_pin_key(h, &hid));
                let badge = match (h.kind, h.style) {
                    (DeviceKind::Wheel, _) => "Wheel".to_string(),
                    (DeviceKind::FlightStick, _) => "Flight".to_string(),
                    (DeviceKind::Joystick, _) => "Joystick".to_string(),
                    (DeviceKind::Gamepad, Style::PlayStation) => "PlayStation".to_string(),
                    (DeviceKind::Gamepad, Style::Nintendo) => "Nintendo".to_string(),
                    (DeviceKind::Gamepad, Style::Xbox) => "HID".to_string(),
                };
                out.push(DeviceInfo {
                    id: pin.to_token(),
                    label: friendly_name_for(&h.product, h.style, h.kind),
                    badge,
                    kind: h.kind,
                    style: h.style,
                    active: is_active(&state),
                });
            }
        }
        // Extended Xbox / GIP controllers beyond XInput's 4-slot limit (or any WGI pad
        // currently active when no XInput slot is active).
        let wgi_overflow = self.wgi_snap.len() > x_count;
        for (idx, w) in self.wgi_snap.iter().enumerate() {
            let active = is_active(&w.state);
            let twin = self
                .known
                .iter()
                .any(|k| k.id == Seat::Wgi(w.id) && matches!(k.twin_of, Some(Seat::XInput(_))));
            if twin || !wgi_overflow || (idx < x_count && !(active && !any_x_active)) {
                continue;
            }
            out.push(DeviceInfo {
                id: DevicePin::Wgi(w.id).to_token(),
                label: friendly_name_for(&w.product, Style::Xbox, DeviceKind::Gamepad),
                badge: format!("Extended #{}", idx + 1),
                kind: DeviceKind::Gamepad,
                style: Style::Xbox,
                active,
            });
        }
        disambiguate_device_labels(&mut out);
        out
    }

    /// Combined triggers (`lt`, `rt`), strongest right-stick deflection `(rx, ry)`, and
    /// whether any controller is currently connected, across all live pads (for Layout Studio).
    pub fn studio_analog(&self) -> (bool, bool, f32, f32, bool) {
        let mut lt = false;
        let mut rt = false;
        let mut rx = 0.0f32;
        let mut ry = 0.0f32;
        let mut best_sq = 0.0f32;
        let mut any = false;
        let mut merge = |s: State| {
            any = true;
            lt |= s.lt > 0.5;
            rt |= s.rt > 0.5;
            let sq = s.rx * s.rx + s.ry * s.ry;
            if sq > best_sq {
                best_sq = sq;
                rx = s.rx;
                ry = s.ry;
            }
        };
        if self.xinput.is_some() {
            for (&conn, &state) in self.connected.iter().zip(self.x_state.iter()) {
                if conn {
                    merge(state);
                }
            }
        }
        for h in self
            .hid
            .lock()
            .iter()
            .filter(|h| h.alive.load(Ordering::Relaxed))
        {
            merge(*h.state.lock());
        }
        for w in self.wgi_snap.iter() {
            merge(w.state);
        }
        if best_sq < 0.22 * 0.22 {
            (rx, ry) = (0.0, 0.0);
        }
        (lt, rt, rx, ry, any)
    }

    /// Combined triggers (`lt`, `rt`) and strongest right-stick deflection `(rx, ry)`
    /// restricted to controllers seated in `flat_seats` (for monitor-scoped `ShellUi`).
    pub fn studio_analog_for(&self, flat_seats: &[usize]) -> (f32, f32, f32, f32) {
        let (mut lt, mut rt) = (0.0f32, 0.0f32);
        let (mut rx, mut ry, mut best_sq) = (0.0f32, 0.0f32, 0.0f32);
        let mut merge = |s: State| {
            lt = lt.max(s.lt);
            rt = rt.max(s.rt);
            let sq = s.rx * s.rx + s.ry * s.ry;
            if sq > best_sq {
                best_sq = sq;
                rx = s.rx;
                ry = s.ry;
            }
        };
        let mut hid_guard = None;
        let hid_gen_ok = self.hid_meta_gen == self.hid_gen.load(Ordering::Acquire)
            && self.hid_states.len() == self.hid_meta.len();
        for &seat_idx in flat_seats {
            let Some(seat) = self.seats.get(seat_idx).and_then(Option::as_ref) else {
                continue;
            };
            match seat {
                Seat::XInput(slot) => {
                    let i = *slot as usize;
                    if self.xinput.is_some()
                        && self.connected.get(i).copied().unwrap_or(false)
                        && let Some(&state) = self.x_state.get(i)
                    {
                        merge(state);
                    }
                }
                Seat::Wgi(id) => {
                    if let Some(w) = self.wgi_snap.iter().find(|w| w.id == *id) {
                        merge(w.state);
                    }
                }
                s @ Seat::Device { .. } if hid_gen_ok => {
                    if let Some(r) = self.hid_snapshot_reading(s, false, false) {
                        merge(r.state);
                    }
                }
                s @ Seat::Device { .. } => {
                    let hid = hid_guard.get_or_insert_with(|| self.hid.lock());
                    if let Some(h) = hid
                        .iter()
                        .find(|h| h.alive.load(Ordering::Relaxed) && same_device_seat(h, hid, s))
                    {
                        merge(*h.state.lock());
                    }
                }
            }
        }
        if best_sq < 0.22 * 0.22 {
            (rx, ry) = (0.0, 0.0);
        }
        (lt, rt, rx, ry)
    }

    /// Each controller read, with its buttons now (`peerparty --pads`).
    pub fn describe(&mut self) -> Vec<(String, u32)> {
        let mut out = Vec::new();
        let mut x_count = 0usize;
        if let Some(get) = self.xinput {
            for pad in 0..4u32 {
                let mut s = [0u8; STATE_LEN];
                // SAFETY: `get` is a loaded `XInputGetState` pointer and `s` is a valid `STATE_LEN`-byte output buffer.
                let rc = unsafe { get(pad, &mut s) };
                if rc == 0 {
                    x_count += 1;
                    out.push((format!("XInput slot {pad}"), from_xinput(&s).with_stick()));
                }
            }
        }
        for h in self
            .hid
            .lock()
            .iter()
            .filter(|h| h.alive.load(Ordering::Relaxed))
        {
            let serial_hint = h.path.rsplit('#').nth(1).unwrap_or("");
            out.push((
                format!(
                    "HID {:04x}:{:04x} {:?} {:?} ({serial_hint})",
                    h.vid, h.pid, h.kind, h.style
                ),
                h.state.lock().with_stick(),
            ));
        }
        if self.wgi_snap.len() > x_count {
            for (idx, w) in self.wgi_snap.iter().enumerate().skip(x_count) {
                out.push((
                    format!(
                        "WGI {:04x}:{:04x} #{} ({})",
                        w.vid,
                        w.pid,
                        idx + 1,
                        DevicePin::Wgi(w.id).to_token()
                    ),
                    w.state.with_stick(),
                ));
            }
        }
        out
    }
}

/// Shared keys cannot identify a device, so both fall back to the virtual pad.
pub(super) fn unique_keys(mut readings: &mut [Option<Reading>]) {
    while let Some((first, rest)) = readings.split_first_mut() {
        if let Some(key) = first.as_ref().map(|r| r.hid_key).filter(|&k| k != 0) {
            let mut dup = false;
            for slot in rest.iter_mut() {
                if let Some(r) = slot.as_mut()
                    && r.hid_key == key
                {
                    r.hid_key = 0;
                    dup = true;
                }
            }
            if dup && let Some(r) = first.as_mut() {
                r.hid_key = 0;
            }
        }
        readings = rest;
    }
}
