use std::sync::atomic::Ordering;
use std::time::Instant;

use super::hid::*;
use super::seats::*;
use super::*;

impl Pads {
    pub fn poll(&mut self) -> u32 {
        self.tick_rumble();
        self.polls += 1;
        self.homes.clear();
        self.newly_seated.clear();
        self.newly_confirmed.clear();
        let scan_idle = self.scan.as_ref().is_none_or(|t| t.is_finished());
        #[cfg(target_os = "linux")]
        let hotplug = scan_idle && self.hotplug_dirty.swap(false, Ordering::AcqRel);
        #[cfg(not(target_os = "linux"))]
        let hotplug = false;
        if scan_idle && (hotplug || self.last_scan.is_none_or(|t| t.elapsed() > Duration::from_secs(3))) {
            self.last_scan = Some(Instant::now());
            if let Some(t) = self.scan.take() {
                let _ = t.join();
            }
            let (hid, scanned, threads) = (self.hid.clone(), self.scanned.clone(), self.threads.clone());
            #[cfg(windows)]
            let x_ig = self.x_ig.clone();
            self.scan = std::thread::Builder::new()
                .name("peerparty-pad-scan".into())
                .spawn(move || {
                    #[cfg(windows)]
                    scan_hid(&hid, &x_ig, &threads);
                    #[cfg(not(windows))]
                    scan_hid(&hid, &threads);
                    scanned.store(true, Ordering::Release);
                })
                .ok();
        }
        let mut live: Vec<Live> = Vec::new();
        let mut x_skipped = false;
        if let Some(get) = self.xinput {
            for pad in 0..4u32 {
                let i = pad as usize;
                if !self.connected[i] && self.tried[i].is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
                    x_skipped = true;
                    continue;
                }
                self.poll_xinput_slot(get, pad, &mut live);
            }
        }
        self.wgi_snap = self.wgi.snapshot();
        // If WGI already sees more gamepads than XInput does while some XInput slots were
        // skipped by the 2-second disconnect backoff (e.g. a wireless controller just woke
        // up), probe those XInput slots immediately so WGI never races ahead of XInput.
        if let Some(get) = self.xinput
            && x_skipped
            && self.wgi_snap.len() > self.connected.iter().filter(|&&c| c).count()
        {
            for pad in 0..4u32 {
                let i = pad as usize;
                if !self.connected[i] && self.tried[i].is_some() {
                    self.tried[i] = None;
                    self.poll_xinput_slot(get, pad, &mut live);
                }
            }
        }
        #[cfg(windows)]
        self.correlate_xinput_hid();
        {
            let hid = self.hid.clone();
            let mut hid = hid.lock().unwrap();
            hid.retain(|h| h.alive.load(Ordering::Acquire));
            #[cfg(target_os = "linux")]
            if let Some(ref last_path) = self.hid_last_active
                && !hid.iter().any(|h| h.path == *last_path)
            {
                self.hid_last_active = None;
            }
            let meta: Vec<(Seat, u64)> = hid.iter().map(|h| (device_seat(h, &hid), hid_pin_key(h, &hid))).collect();
            for (h, (id, pin_key)) in hid.iter_mut().zip(meta) {
                let s = *h.state.lock().unwrap_or_else(|e| e.into_inner());
                #[cfg(target_os = "linux")]
                if h.ff.is_some() && s.in_use() && self.hid_last_active.as_deref() != Some(h.path.as_str()) {
                    self.hid_last_active = Some(h.path.clone());
                }
                let home = s.buttons & HOME != 0;
                let pressed = home && !h.home;
                h.home = home;
                h.stick = s.stick(h.stick);
                live.push(Live { id, pin: DevicePin::Hid(pin_key), name: format!("HID {:04x}:{:04x}", h.vid, h.pid), style: h.style, kind: h.kind, state: s, dir: h.stick, home: pressed });
            }
        }
        // Extended Xbox / GIP controllers beyond XInput's 4-slot cap (`Windows.Gaming.Input`).
        // Exposed when more WGI gamepads exist than live XInput slots (after waking any
        // backed-off XInput slots above), or when explicitly pinned or already seated. Any
        // WGI mirror of an XInput 0..3 pad appears after it in `live`, so `first_use` twin
        // detection suppresses duplicates automatically.
        let x_count = self.connected.iter().filter(|&&c| c).count();
        let wgi_overflow = self.wgi_snap.len() > x_count;
        if wgi_overflow && !self.wgi_overflow_logged {
            self.wgi_overflow_logged = true;
            self.notes.push(format!("input: WGI overflow active ({} WGI gamepads, {x_count} XInput slots)", self.wgi_snap.len()));
        } else if !wgi_overflow {
            self.wgi_overflow_logged = false;
        }
        self.wgi_stick.retain(|id, _| self.wgi_snap.iter().any(|w| w.id == *id));
        for (idx, w) in self.wgi_snap.iter().enumerate() {
            let pinned = self.pins.iter().any(|p| *p == Some(DevicePin::Wgi(w.id)));
            let seated = self.seats.iter().any(|s| matches!(s, Some(Seat::Wgi(id)) if *id == w.id));
            if !wgi_overflow && !pinned && !seated {
                continue;
            }
            let entry = self.wgi_stick.entry(w.id).or_insert(0);
            *entry = w.state.stick(*entry);
            let dir = *entry;
            let name = if w.vid != 0 || w.pid != 0 {
                format!("WGI {:04x}:{:04x} #{}", w.vid, w.pid, idx + 1)
            } else {
                format!("WGI gamepad #{}", idx + 1)
            };
            live.push(Live { id: Seat::Wgi(w.id), pin: DevicePin::Wgi(w.id), name, style: Style::Xbox, kind: DeviceKind::Gamepad, state: w.state, dir, home: false });
        }
        self.place(&live);
        self.claim_press.resize(self.seats.len(), None);
        let now = Instant::now();
        for (k, seat) in self.seats.iter().enumerate() {
            let Some(at) = self.claim_press[k] else { continue };
            let expired = now.saturating_duration_since(at) >= CLAIM_PRESS_WINDOW;
            let released = seat
                .as_ref()
                .and_then(|s| live.iter().find(|l| l.id.same(s)))
                .is_none_or(|l| l.state.buttons == 0);
            if expired || released {
                self.claim_press[k] = None;
            }
        }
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
            let twin = self.known.iter().any(|k| k.id.same(&l.id) && k.twin_of.is_some());
            let seat = self.seat_of(&l.id);
            match seat {
                Some(k) => self.per[k] = b,
                None if !twin && l.state.in_use() => self.spare |= b,
                None => {}
            }
            // A twin's Home is its pad's, which has one of its own.
            if l.home && !twin {
                self.homes.push((seat, l.name.clone()));
            }
        }
        self.right_stick_y = ry_peak;
        let lt_down = if self.triggers & TRIG_LT != 0 { lt_max > 0.30 } else { lt_max > 0.55 };
        let rt_down = if self.triggers & TRIG_RT != 0 { rt_max > 0.30 } else { rt_max > 0.55 };
        self.triggers = (if lt_down { TRIG_LT } else { 0 }) | (if rt_down { TRIG_RT } else { 0 });
        self.last_buttons = all;
        all
    }

    /// Reads one XInput slot (`0..3`), updating cached slot state and appending to `live`.
    pub(super) fn poll_xinput_slot(&mut self, get: GetStateFn, pad: u32, live: &mut Vec<Live>) {
        let i = pad as usize;
        let mut s = [0u8; STATE_LEN];
        let ok = unsafe { get(pad, &mut s) } == 0;
        self.connected[i] = ok;
        if !ok {
            self.tried[i] = Some(Instant::now());
            #[cfg(windows)]
            if self.x_last_active == Some(pad) {
                self.x_last_active = None;
            }
            self.x_home[i] = true;
            self.x_stick[i] = 0;
            self.x_state[i] = State::default();
            self.x_raw[i] = [0; 12];
            self.x_products[i] = None;
            self.x_ids[i] = None;
            self.x_hid_keys[i] = 0;
            self.x_hid_locked[i] = false;
            return;
        }
        let b = from_xinput(&s);
        #[cfg(windows)]
        if b.in_use() {
            self.x_last_active = Some(pad);
        }
        self.x_state[i] = b;
        self.x_raw[i].copy_from_slice(&s[4..16]);
        let home = b.buttons & HOME != 0;
        let pressed = home && !self.x_home[i];
        self.x_home[i] = home;
        self.x_stick[i] = b.stick(self.x_stick[i]);
        live.push(Live { id: Seat::XInput(pad), pin: DevicePin::XInput(pad), name: format!("XInput slot {pad}"), style: Style::Xbox, kind: DeviceKind::Gamepad, state: b, dir: self.x_stick[i], home: pressed });
    }

    /// Pairs each connected XInput slot `0..3` with its `&IG_` HID device's instance key so
    /// Raw Input, direct HID, and DirectInput in split-screen copies keep this copy's own
    /// Xbox controller and isolate other players' controllers.
    #[cfg(windows)]
    pub(super) fn correlate_xinput_hid(&mut self) {
        let mut ig = self.x_ig.lock().unwrap();
        ig.retain(|h| h.alive.load(Ordering::Relaxed));
        for i in 0..4 {
            if !self.connected[i] {
                if self.x_hid_keys[i] != 0 {
                    clear_claim_press_for_slot(&self.seats, &mut self.claim_press, i as u32);
                }
                self.x_hid_keys[i] = 0;
                self.x_hid_locked[i] = false;
            } else if self.x_hid_keys[i] != 0 && !ig.iter().any(|h| h.inst_key == self.x_hid_keys[i]) {
                clear_claim_press_for_slot(&self.seats, &mut self.claim_press, i as u32);
                self.x_hid_keys[i] = 0;
                self.x_hid_locked[i] = false;
            }
        }
        if ig.is_empty() {
            return;
        }
        let snap: Vec<(u16, u16, Option<u8>, u64, State)> = ig
            .iter()
            .filter(|h| h.inst_key != 0)
            .map(|h| (h.vid, h.pid, h.ig_index, h.inst_key, *h.state.lock().unwrap()))
            .collect();
        drop(ig);
        if snap.is_empty() {
            return;
        }
        // 1. Live-input correlation: if an unlocked XInput slot is active and exactly one
        // `&IG_` HID device currently reports the same state, lock that pairing.
        for i in 0..4 {
            if !self.connected[i] || self.x_hid_locked[i] || !self.x_state[i].in_use() {
                continue;
            }
            let xs = self.x_state[i];
            let matches: Vec<&(u16, u16, Option<u8>, u64, State)> = snap.iter().filter(|(_, _, _, _, st)| state_alike(*st, xs)).collect();
            if let [m] = matches.as_slice() {
                let key = m.3;
                for j in 0..4 {
                    if j != i && self.x_hid_keys[j] == key && !self.x_hid_locked[j] {
                        self.x_hid_keys[j] = 0;
                        clear_claim_press_for_slot(&self.seats, &mut self.claim_press, j as u32);
                    }
                }
                let changed = self.x_hid_keys[i] != key;
                self.x_hid_keys[i] = key;
                self.x_hid_locked[i] = true;
                if changed {
                    clear_claim_press_for_slot(&self.seats, &mut self.claim_press, i as u32);
                    self.x_products[i] = None;
                    self.notes.push(format!("input: XInput slot {i} matched to HID {:04x}:{:04x} (hid_key={key:#x}) by live input", m.0, m.1));
                }
            }
        }
        // 2. Boot-time / reconnect assignment for slots without a key yet: unique `(vid, pid)`
        // locks immediately; identical pads fall back to `&IG_0{slot}` or unclaimed order
        // (tentative until live input verifies).
        for i in 0..4 {
            if !self.connected[i] || self.x_hid_keys[i] != 0 {
                continue;
            }
            let ids = *self.x_ids[i].get_or_insert_with(|| xinput_ids(i as u32).unwrap_or((0, 0)));
            let claimed = |key: u64| self.x_hid_keys.contains(&key);
            let matching: Vec<&(u16, u16, Option<u8>, u64, State)> = if ids != (0, 0) {
                snap.iter().filter(|(v, p, _, k, _)| (*v, *p) == ids && !claimed(*k)).collect()
            } else {
                snap.iter().filter(|(_, _, _, k, _)| !claimed(*k)).collect()
            };
            let picked = match matching.as_slice() {
                [only] => Some((*only, ids != (0, 0))),
                many if !many.is_empty() => many
                    .iter()
                    .find(|(_, _, ig_idx, _, _)| *ig_idx == Some(i as u8))
                    .or_else(|| many.first())
                    .map(|m| (*m, false)),
                _ => None,
            };
            if let Some((m, locked)) = picked {
                clear_claim_press_for_slot(&self.seats, &mut self.claim_press, i as u32);
                self.x_hid_keys[i] = m.3;
                self.x_hid_locked[i] = locked;
                self.x_products[i] = None;
                self.notes.push(format!(
                    "input: XInput slot {i} paired with HID {:04x}:{:04x} (hid_key={:#x}, {})",
                    m.0,
                    m.1,
                    m.3,
                    if locked { "unique device" } else { "tentative until pressed" }
                ));
            }
        }
    }

}

impl Pads {
    /// Each seat's controller as the last poll read it: None for a seat with none, or
    /// whose controller is away now. A seat isn't handed to another controller while
    /// one is open (`free_seat`), so a copy given seat 0 doesn't get the next player's.
    pub fn readings(&self) -> Vec<Option<Reading>> {
        let hid = self.hid.lock().unwrap();
        let mut out: Vec<Option<Reading>> = self
            .seats
            .iter()
            .enumerate()
            .map(|(k, seat)| {
                let claim_press = self.claim_press.get(k).is_some_and(Option::is_some);
                match seat.as_ref()? {
                    Seat::XInput(slot) => {
                        let i = *slot as usize;
                        let wgi_id = self
                            .known
                            .iter()
                            .find_map(|k| match (&k.id, &k.twin_of) {
                                (Seat::Wgi(wid), Some(Seat::XInput(s))) if s == slot => Some(*wid),
                                _ => None,
                            })
                            .unwrap_or(0);
                        (self.xinput.is_some() && self.connected[i]).then(|| Reading {
                            name: format!("XInput slot {slot}"),
                            style: Style::Xbox,
                            kind: DeviceKind::Gamepad,
                            state: self.x_state[i],
                            xinput: Some((*slot, self.x_raw[i])),
                            hid_key: self.x_hid_keys[i],
                            wgi_id,
                            claim_press,
                        })
                    }
                    Seat::Wgi(id) => self.wgi_snap.iter().enumerate().find(|(_, w)| w.id == *id).map(|(idx, w)| Reading {
                        name: if w.vid != 0 || w.pid != 0 {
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
                    s @ Seat::Device { .. } => hid.iter().find(|h| h.alive.load(Ordering::Relaxed) && device_seat(h, &hid).same(s)).map(|h| Reading {
                        name: format!("HID {:04x}:{:04x}", h.vid, h.pid),
                        style: h.style,
                        kind: h.kind,
                        state: *h.state.lock().unwrap(),
                        xinput: None,
                        // On Linux/SteamOS, `h.key(&hid)` is a Linux evdev hash (`phys`/`path`/`uniq`)
                        // that never matches Windows/Wine HID paths inside Proton. Sending a
                        // non-zero unmatchable `hid_key` makes the hook delay XInput waiting for
                        // a native HID open that can never match; `0` marks a pure SHM VirtualPad.
                        hid_key: if cfg!(windows) { h.key(&hid) } else { 0 },
                        wgi_id: 0,
                        claim_press,
                    }),
                }
            })
            .collect();
        unique_keys(&mut out);
        out
    }

    /// Whether the first HID scan is done, so `found` names every controller there is.
    pub fn scanned(&self) -> bool {
        self.scanned.load(Ordering::Acquire)
    }

    /// The controllers the last poll read, by name ("XInput slot 0", "HID 054c:0ce6"),
    /// for the game's log.
    pub fn found(&self) -> Vec<String> {
        let mut out: Vec<String> = (0..4).filter(|&i| self.xinput.is_some() && self.connected[i]).map(|i| format!("XInput slot {i}")).collect();
        let x_count = out.len();
        for h in self.hid.lock().unwrap().iter().filter(|h| h.alive.load(Ordering::Relaxed)) {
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

    /// Live connected controllers, wheels, and sticks for UI device pickers. When
    /// `ignore_nav` is `true`, D-pad and Left Stick movement do not mark `active` so
    /// controller UI navigation doesn't flash the device green.
    pub fn device_list_for_ui(&mut self, ignore_nav: bool) -> Vec<DeviceInfo> {
        let is_active = |s: &State| if ignore_nav { s.in_use_non_nav() } else { s.in_use() };
        let mut out = Vec::new();
        let mut x_count = 0usize;
        let mut any_x_active = false;
        if self.xinput.is_some() {
            for slot in 0..4u32 {
                let i = slot as usize;
                if !self.connected[i] {
                    continue;
                }
                x_count += 1;
                let active = is_active(&self.x_state[i]);
                any_x_active |= active;
                let product = if let Some(p) = self.x_products[i].as_deref() {
                    p.to_string()
                } else {
                    #[cfg(windows)]
                    let resolved = self.xinput_slot_product(slot);
                    #[cfg(not(windows))]
                    let resolved = String::new();
                    self.x_products[i] = Some(resolved.clone());
                    resolved
                };
                out.push(DeviceInfo {
                    id: DevicePin::XInput(slot).to_token(),
                    label: friendly_name_for(&product, Style::Xbox, DeviceKind::Gamepad),
                    badge: format!("XInput {}", slot + 1),
                    kind: DeviceKind::Gamepad,
                    style: Style::Xbox,
                    active,
                });
            }
        }
        {
            let hid = self.hid.lock().unwrap();
            for h in hid.iter().filter(|h| h.alive.load(Ordering::Relaxed)) {
                let state = *h.state.lock().unwrap();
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
            let twin_of_x = self.known.iter().any(|k| k.id == Seat::Wgi(w.id) && matches!(k.twin_of, Some(Seat::XInput(_))));
            if twin_of_x {
                continue;
            }
            let show = (wgi_overflow && idx >= x_count) || (active && !any_x_active && wgi_overflow);
            if !show {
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
        let mut any = false;
        let mut merge = |s: State| {
            any = true;
            lt |= s.lt > 0.5;
            rt |= s.rt > 0.5;
            if s.rx.hypot(s.ry) > rx.hypot(ry) {
                rx = s.rx;
                ry = s.ry;
            }
        };
        if self.xinput.is_some() {
            for i in 0..4 {
                if self.connected[i] {
                    merge(self.x_state[i]);
                }
            }
        }
        for h in self.hid.lock().unwrap().iter().filter(|h| h.alive.load(Ordering::Relaxed)) {
            merge(*h.state.lock().unwrap());
        }
        for w in &self.wgi_snap {
            merge(w.state);
        }
        if rx.hypot(ry) < 0.22 {
            (rx, ry) = (0.0, 0.0);
        }
        (lt, rt, rx, ry, any)
    }

    /// Combined triggers (`lt`, `rt`) and strongest right-stick deflection `(rx, ry)`
    /// restricted to controllers seated in `flat_seats` (for monitor-scoped `ShellUi`).
    pub fn studio_analog_for(&self, flat_seats: &[usize]) -> (f32, f32, f32, f32) {
        let mut lt = 0.0f32;
        let mut rt = 0.0f32;
        let mut rx = 0.0f32;
        let mut ry = 0.0f32;
        let mut merge = |s: State| {
            lt = lt.max(s.lt);
            rt = rt.max(s.rt);
            if s.rx.hypot(s.ry) > rx.hypot(ry) {
                rx = s.rx;
                ry = s.ry;
            }
        };
        let hid = self.hid.lock().unwrap();
        for &seat_idx in flat_seats {
            let Some(seat) = self.seats.get(seat_idx).and_then(Option::as_ref) else { continue };
            match seat {
                Seat::XInput(slot) => {
                    let i = *slot as usize;
                    if self.xinput.is_some() && i < 4 && self.connected[i] {
                        merge(self.x_state[i]);
                    }
                }
                Seat::Wgi(id) => {
                    if let Some(w) = self.wgi_snap.iter().find(|w| w.id == *id) {
                        merge(w.state);
                    }
                }
                s @ Seat::Device { .. } => {
                    if let Some(h) = hid.iter().find(|h| h.alive.load(Ordering::Relaxed) && device_seat(h, &hid).same(s)) {
                        merge(*h.state.lock().unwrap());
                    }
                }
            }
        }
        if rx.hypot(ry) < 0.22 {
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
                if unsafe { get(pad, &mut s) } == 0 {
                    x_count += 1;
                    out.push((format!("XInput slot {pad}"), from_xinput(&s).with_stick()));
                }
            }
        }
        for h in self.hid.lock().unwrap().iter().filter(|h| h.alive.load(Ordering::Relaxed)) {
            let serial_hint = h.path.rsplit('#').nth(1).unwrap_or("");
            out.push((format!("HID {:04x}:{:04x} {:?} {:?} ({serial_hint})", h.vid, h.pid, h.kind, h.style), h.state.lock().unwrap().with_stick()));
        }
        if self.wgi_snap.len() > x_count {
            for (idx, w) in self.wgi_snap.iter().enumerate().skip(x_count) {
                out.push((format!("WGI {:04x}:{:04x} #{} ({})", w.vid, w.pid, idx + 1, DevicePin::Wgi(w.id).to_token()), w.state.with_stick()));
            }
        }
        out
    }
}

/// A key two readings share names neither: the game's hook couldn't tell which device
/// is whose, so both are left to the virtual pad.
pub(super) fn unique_keys(readings: &mut [Option<Reading>]) {
    let keys: Vec<u64> = readings.iter().flatten().map(|r| r.hid_key).collect();
    for r in readings.iter_mut().flatten() {
        if r.hid_key != 0 && keys.iter().filter(|k| **k == r.hid_key).count() > 1 {
            r.hid_key = 0;
        }
    }
}
