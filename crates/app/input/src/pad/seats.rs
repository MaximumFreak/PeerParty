use std::time::{Duration, Instant};

use super::hid::*;
use super::*;

impl Pads {
    /// Marks the Home/Guide button as already held on every connected pad so a press carried
    /// over from closing an external overlay does not immediately re-trigger ours.
    pub fn hold_home(&mut self) {
        self.x_home = [true; 4];
        for h in self.hid.lock().iter_mut() {
            h.home = true;
        }
    }

    /// Clears the 2-second disconnect backoff on empty XInput slots (called when Windows
    /// reports `WM_DEVICECHANGE` so waking wireless controllers appear immediately).
    pub fn wake_xinput(&mut self) {
        self.tried = [None; 4];
    }

    pub(super) fn clear_claim_press(&mut self, k: usize) {
        if let Some(c) = self.claim_press.get_mut(k) {
            *c = None;
        }
    }

    /// A split-screen session's seats, one per pane: which of them a controller used for
    /// the first time may take. A seat that turns `No` lets its controller go (it takes
    /// another seat at its next use, if one is open).
    pub fn set_open(&mut self, open: Vec<Open>) {
        self.release_closed_seats(&open);
        self.open = open;
    }

    /// Like [`Self::set_open`], reusing the internal `open` buffer from a borrowed slice.
    pub fn set_open_slice(&mut self, open: &[Open]) {
        self.release_closed_seats(open);
        self.open.clear();
        self.open.extend_from_slice(open);
    }

    fn release_closed_seats(&mut self, open: &[Open]) {
        if self.seats.len() < open.len() {
            self.seats.resize(open.len(), None);
        }
        self.claim_press.resize(self.seats.len(), None);
        self.tentative.resize(self.seats.len(), false);
        for (k, o) in open.iter().enumerate() {
            if *o == Open::No && self.seats.get(k).is_some_and(Option::is_some) {
                let name = self.name_of(self.seats.get(k).and_then(Option::as_ref));
                if let Some(slot) = self.seats.get_mut(k) {
                    *slot = None;
                }
                if let Some(slot) = self.tentative.get_mut(k) {
                    *slot = false;
                }
                self.clear_claim_press(k);
                self.notes.push(format!(
                    "input: {name} let go of seat {k}: that player takes no controller now"
                ));
            }
        }
    }

    /// Specific physical controllers pinned per seat (`--inputs xinput:0,wgi:...,hid:...`).
    pub fn set_pins(&mut self, pins: Vec<Option<DevicePin>>) {
        if self.seats.len() < pins.len() {
            self.seats.resize(pins.len(), None);
        }
        self.claim_press.resize(self.seats.len(), None);
        self.tentative.resize(self.seats.len(), false);
        self.pins = pins;
    }

    /// Remaps existing `seats`, `claim_press`, and `tentative` according to `old_to_new`
    /// (`(old_flat, new_flat)` pairs) when `seat_map` renumbers flat seats (e.g.
    /// transitioning between single-pad and multi-pad layouts), so active players never
    /// have their controllers stolen.
    pub fn remap_seats(&mut self, new_len: usize, old_to_new: &[(usize, usize)]) {
        let mut new_seats = vec![None; new_len];
        let mut new_claims = vec![None; new_len];
        let mut new_tentative = vec![false; new_len];
        for &(old, new) in old_to_new {
            if new < new_len {
                if let Some(seat) = self.seats.get(old).cloned().flatten()
                    && let Some(slot) = new_seats.get_mut(new)
                {
                    *slot = Some(seat);
                }
                if let Some(claim) = self.claim_press.get(old).copied().flatten()
                    && let Some(slot) = new_claims.get_mut(new)
                {
                    *slot = Some(claim);
                }
                if let Some(&t) = self.tentative.get(old)
                    && let Some(slot) = new_tentative.get_mut(new)
                {
                    *slot = t;
                }
            }
        }
        self.seats = new_seats;
        self.claim_press = new_claims;
        self.tentative = new_tentative;
    }

    /// Marks which seats are explicitly configured for a controller (`SlotInput::Controller`),
    /// allowing unambiguous pre-seating once the initial device scan completes.
    pub fn set_explicit_pads(&mut self, explicit: Vec<bool>) {
        self.explicit_pads = explicit;
    }

    /// Whether seat `k` currently holds a tentative boot-placed Auto controller that has
    /// not yet received real input.
    pub fn is_tentative(&self, k: usize) -> bool {
        self.tentative.get(k).copied().unwrap_or(false)
            && self.seats.get(k).is_some_and(Option::is_some)
    }

    /// Whether at least one physical controller is currently connected on this PC.
    pub fn has_any_physical_pad(&self) -> bool {
        self.last_live_count > 0
            || self.connected.iter().any(|&c| c)
            || !self.wgi_snap.is_empty()
            || self
                .hid
                .lock()
                .iter()
                .any(|h| h.alive.load(Ordering::Relaxed))
    }

    /// Runs/waits for the initial HID + `&IG_` device scan synchronously (bounded to
    /// `timeout`), then performs an immediate poll so pinned, explicit, and tentative Auto
    /// seats (including correlated `&IG_` `hid_key`s) are ready before launching copy 0.
    pub fn scan_initial(&mut self, timeout: Duration) {
        let start = Instant::now();
        if !self.scanned() && self.scanner.is_idle() {
            self.last_scan = Some(start);
            self.trigger_scan();
        }
        if !self.scanned() {
            let remaining = timeout.saturating_sub(start.elapsed());
            self.scanner.wait_scanned(&self.scanned, remaining);
        }
        self.poll();
        let x_count = self.connected.iter().filter(|&&c| c).count();
        let hid_count = self
            .hid
            .lock()
            .iter()
            .filter(|h| h.alive.load(Ordering::Relaxed))
            .count();
        let wgi_count = self.wgi_snap.len();
        self.notes.push(format!(
            "input: pre-launch controller scan finished in {} ms (scanned={}, xinput={x_count}, hid={hid_count}, wgi={wgi_count})",
            start.elapsed().as_millis(),
            self.scanned()
        ));
    }

    /// Migrates an untouched tentative Auto pad from `from_seat` to the next open
    /// `Open::Yes` unpinned empty seat (e.g. when Player 1 starts playing on KB/M).
    /// Returns `Some((to_seat, controller_name))` on migration.
    pub fn migrate_tentative(&mut self, from_seat: usize) -> Option<(usize, String)> {
        if !self.is_tentative(from_seat) {
            return None;
        }
        let to = (0..self.seats.len()).find(|&k| {
            k != from_seat
                && self.open.get(k) == Some(&Open::Yes)
                && self.pins.get(k).is_none_or(Option::is_none)
                && self.seats.get(k).is_some_and(Option::is_none)
        })?;
        let seat = self.seats.get_mut(from_seat)?.take()?;
        let name = self.name_of(Some(&seat));
        if let Some(slot) = self.tentative.get_mut(from_seat) {
            *slot = false;
        }
        self.clear_claim_press(from_seat);
        if let Some(slot) = self.seats.get_mut(to) {
            *slot = Some(seat);
        }
        if let Some(slot) = self.tentative.get_mut(to) {
            *slot = true;
        }
        self.clear_claim_press(to);
        self.notes.push(format!("input: migrated untouched tentative controller {name} from seat {from_seat} to seat {to}"));
        Some((to, name))
    }

    /// Swaps the controllers of seats `a` and `b` (a player's overlay asked).
    pub fn swap(&mut self, a: usize, b: usize) {
        let n = self.seats.len().max(a + 1).max(b + 1);
        self.seats.resize(n, None);
        self.claim_press.resize(n, None);
        self.tentative.resize(n, false);
        self.seats.swap(a, b);
        if let Some(slot) = self.claim_press.get_mut(a) {
            *slot = None;
        }
        if let Some(slot) = self.claim_press.get_mut(b) {
            *slot = None;
        }
        if let Some(slot) = self.tentative.get_mut(a) {
            *slot = false;
        }
        if let Some(slot) = self.tentative.get_mut(b) {
            *slot = false;
        }
        if self.pins.len() < n && self.pins.iter().any(Option::is_some) {
            self.pins.resize(n, None);
        }
        if a < self.pins.len() && b < self.pins.len() {
            self.pins.swap(a, b);
        }
        if self.explicit_pads.len() < n && self.explicit_pads.iter().any(|&e| e) {
            self.explicit_pads.resize(n, false);
        }
        if a < self.explicit_pads.len() && b < self.explicit_pads.len() {
            self.explicit_pads.swap(a, b);
        }
    }

    /// Seat `k` lets its controller go: the next controller used takes it (that one
    /// included).
    pub fn free(&mut self, k: usize) {
        if let Some(s) = self.seats.get_mut(k) {
            *s = None;
        }
        self.clear_claim_press(k);
        if let Some(t) = self.tentative.get_mut(k) {
            *t = false;
        }
        if let Some(p) = self.pins.get_mut(k) {
            *p = None;
        }
        if let Some(e) = self.explicit_pads.get_mut(k) {
            *e = false;
        }
    }

    /// What each seat holds now (None: no controller).
    pub fn seat_info(&self) -> Vec<Option<SeatInfo>> {
        let hid = self.hid.lock();
        self.seats
            .iter()
            .map(|s| {
                let s = s.as_ref()?;
                let k = self.known.iter().find(|k| k.id.same(s))?;
                let here = match s {
                    Seat::XInput(slot) => {
                        self.connected.get(*slot as usize).copied().unwrap_or(false)
                    }
                    Seat::Wgi(id) => self.wgi_snap.iter().any(|w| w.id == *id),
                    Seat::Device { .. } => hid
                        .iter()
                        .any(|h| h.alive.load(Ordering::Relaxed) && same_device_seat(h, &hid, s)),
                };
                Some(SeatInfo {
                    style: k.style,
                    name: k.name.clone(),
                    here,
                })
            })
            .collect()
    }

    /// Lock-free style lookup for seat `k`, matching [`Self::seat_info`] without cloning names
    /// or locking `hid`.
    pub fn seat_style(&self, k: usize) -> Option<Style> {
        let s = self.seats.get(k)?.as_ref()?;
        self.known.iter().find(|c| c.id.same(s)).map(|c| c.style)
    }

    /// Whether seat `k` holds a known, non-tentative controller, matching [`Self::seat_info`]
    /// without cloning names or locking `hid`.
    pub fn is_seat_confirmed(&self, k: usize) -> bool {
        self.seat_style(k).is_some() && !self.is_tentative(k)
    }

    /// Canonical `DevicePin::to_token()` for whatever controller currently holds `flat_seat`.
    pub fn seat_pin_token(&self, flat_seat: usize) -> Option<String> {
        let s = self.seats.get(flat_seat)?.as_ref()?;
        let pin = match s {
            Seat::XInput(slot) => DevicePin::XInput(*slot),
            Seat::Wgi(id) => DevicePin::Wgi(*id),
            Seat::Device { .. } => {
                let hid = self.hid.lock();
                let h = hid
                    .iter()
                    .find(|h| h.alive.load(Ordering::Relaxed) && same_device_seat(h, &hid, s))?;
                DevicePin::Hid(hid_pin_key(h, &hid))
            }
        };
        Some(pin.to_token())
    }

    /// Product name for XInput slot `slot`: prefers the exact paired `&IG_` HID device's
    /// product string (`x_hid_keys[slot]`) so two controllers sharing VID/PID (such as
    /// Xbox 360 and third-party XInput pads using `045e:028e`) keep their own names.
    #[cfg(windows)]
    pub(super) fn xinput_slot_product(&self, slot: u32) -> String {
        let key = self.x_hid_keys.get(slot as usize).copied().unwrap_or(0);
        if key != 0
            && let Some(p) = self
                .x_ig
                .lock()
                .iter()
                .find(|h| h.inst_key == key && !h.product.is_empty())
                .map(|h| h.product.clone())
        {
            return p;
        }
        xinput_ids(slot)
            .and_then(|(vid, pid)| xinput_product(vid, pid))
            .unwrap_or_default()
    }

    /// Seat `k`'s controller's name for its player ("XBOX 360 For Windows"): the
    /// device's product name, else one for its kind (`friendly_name_for`). Asked once per
    /// seating: an XInput controller's means a look through the HID devices.
    pub fn product_name(&self, k: usize) -> Option<String> {
        let s = self.seats.get(k)?.as_ref()?;
        let style = self
            .known
            .iter()
            .find(|c| c.id.same(s))
            .map_or(Style::Xbox, |c| c.style);
        let (product, kind) = match s {
            #[cfg(windows)]
            Seat::XInput(slot) => (self.xinput_slot_product(*slot), DeviceKind::Gamepad),
            #[cfg(not(windows))]
            Seat::XInput(_) => (String::new(), DeviceKind::Gamepad),
            Seat::Wgi(id) => (
                self.wgi_snap
                    .iter()
                    .find(|w| w.id == *id)
                    .map(|w| w.product.to_string())
                    .unwrap_or_default(),
                DeviceKind::Gamepad,
            ),
            Seat::Device { .. } => {
                let hid = self.hid.lock();
                hid.iter()
                    .find(|h| same_device_seat(h, &hid, s))
                    .map(|h| (h.product.clone(), h.kind))
                    .unwrap_or_else(|| (String::new(), DeviceKind::Gamepad))
            }
        };
        Some(friendly_name_for(&product, style, kind))
    }

    /// A seat's controller's name for the log.
    pub(super) fn name_of(&self, s: Option<&Seat>) -> String {
        s.and_then(|s| self.known.iter().find(|k| k.id.same(s)))
            .map_or_else(|| "a controller".to_string(), |k| k.name.clone())
    }

    pub(super) fn seat_of(&self, id: &Seat) -> Option<usize> {
        self.seats
            .iter()
            .position(|s| s.as_ref().is_some_and(|s| s.same(id)))
    }

    /// The seat a controller used for the first time takes: the first open one free, then
    /// the first open one whose controller is away, `Yes` ones before `Later` ones. Pinned
    /// seats are reserved for their pinned device while unpinned seats are available; if
    /// all unpinned seats are taken and a pinned seat's device is offline, an unseated
    /// controller of the same kind can claim it so a shifted wireless slot never bricks
    /// the session.
    pub(super) fn free_seat(&mut self, live: &[Live], pin: DevicePin) -> Option<usize> {
        let away = |s: &Option<Seat>| {
            s.as_ref()
                .is_some_and(|s| !live.iter().any(|l| l.id.same(s)))
        };
        let pinned = |k: usize| self.pins.get(k).is_some_and(Option::is_some);
        if self.open.is_empty() {
            if let Some(k) = self
                .seats
                .iter()
                .enumerate()
                .position(|(k, s)| s.is_none() && !pinned(k))
            {
                return Some(k);
            }
            self.seats.push(None);
            self.claim_press.push(None);
            self.tentative.push(false);
            return Some(self.seats.len() - 1);
        }
        for want in [Open::Yes, Open::Later] {
            let open = |k: usize| self.open.get(k) == Some(&want) && !pinned(k);
            if let Some(k) = (0..self.seats.len())
                .find(|&k| open(k) && self.seats.get(k).is_some_and(Option::is_none))
            {
                return Some(k);
            }
            if let Some(k) =
                (0..self.seats.len()).find(|&k| open(k) && self.seats.get(k).is_some_and(away))
            {
                return Some(k);
            }
        }
        let same_kind = |a: DevicePin, b: DevicePin| {
            matches!(
                (a, b),
                (DevicePin::XInput(_), DevicePin::XInput(_))
                    | (DevicePin::Wgi(_), DevicePin::Wgi(_))
                    | (DevicePin::Hid(_), DevicePin::Hid(_))
            )
        };
        for k in 0..self.seats.len() {
            if self.open.get(k) == Some(&Open::No) {
                continue;
            }
            let Some(seat_pin) = self.pins.get(k).copied().flatten() else {
                continue;
            };
            let pin_online = live.iter().any(|l| l.pin == seat_pin);
            let vacant = self.seats.get(k).is_some_and(|s| s.is_none() || away(s));
            if !pin_online && same_kind(pin, seat_pin) && vacant {
                self.notes.push(format!(
                    "input: pinned device {} for seat {k} is offline; allowing {} to claim it",
                    seat_pin.to_token(),
                    pin.to_token()
                ));
                return Some(k);
            }
        }
        None
    }

    /// Whether `pin` is reserved for a currently open seat (`self.open[k] != Open::No`).
    /// Pins on closed or exited seats do not block a controller from claiming another
    /// player's open seat or an offline-pinned seat.
    pub(super) fn pinned_to_open_seat(&self, pin: DevicePin) -> bool {
        self.pins
            .iter()
            .enumerate()
            .any(|(k, p)| *p == Some(pin) && self.open.get(k) != Some(&Open::No))
    }

    /// Seats pinned controllers immediately, pre-seats unambiguous explicit `Controller`
    /// seats and `Auto` seats (`0 < M <= N` gamepads, tentative when `M < N`) at boot,
    /// seats remaining controllers when first used, and keeps track of twins.
    pub(super) fn place(&mut self, live: &[Live]) {
        self.last_live_count = live.len();
        self.tentative.resize(self.seats.len(), false);
        // Known ones follow their device to its path now.
        for l in live {
            match self.known.iter_mut().find(|k| k.id.same(&l.id)) {
                Some(k) => k.id = l.id.clone(),
                None => self.known.push(Known {
                    id: l.id.clone(),
                    name: l.name.to_string(),
                    style: l.style,
                    used: false,
                    buttons: 0,
                    active_at: 0,
                    twin_of: None,
                    disagrees: 0,
                }),
            }
        }
        for s in self.seats.iter_mut().flatten() {
            if let Some(l) = live.iter().find(|l| l.id.same(s)) {
                *s = l.id.clone();
            }
        }
        // 1. Pinned devices bind immediately as soon as they are connected (no button press needed).
        for seat_idx in 0..self.pins.len() {
            let Some(pin) = self.pins.get(seat_idx).copied().flatten() else {
                continue;
            };
            if self.open.get(seat_idx) == Some(&Open::No) {
                continue;
            }
            let Some(l) = live.iter().find(|l| l.pin == pin) else {
                continue;
            };
            if self.seats.len() <= seat_idx {
                self.seats.resize(seat_idx + 1, None);
            }
            self.claim_press.resize(self.seats.len(), None);
            self.tentative.resize(self.seats.len(), false);
            let already = self
                .seats
                .get(seat_idx)
                .and_then(Option::as_ref)
                .is_some_and(|s| s.same(&l.id));
            if !already {
                if let Some(other) = self.seat_of(&l.id) {
                    if let Some(slot) = self.seats.get_mut(other) {
                        *slot = None;
                    }
                    if let Some(slot) = self.tentative.get_mut(other) {
                        *slot = false;
                    }
                    self.clear_claim_press(other);
                }
                if let Some(slot) = self.seats.get_mut(seat_idx) {
                    *slot = Some(l.id.clone());
                }
                if let Some(slot) = self.tentative.get_mut(seat_idx) {
                    *slot = false;
                }
                self.clear_claim_press(seat_idx);
                self.newly_seated.push((seat_idx, l.name.to_string()));
            }
        }
        // 2. Unambiguous boot pre-seating once initial device scan finishes:
        //    (a) Explicit `Controller` seats: whenever unseated live devices <= empty explicit seats.
        //    (b) `Auto` (`Open::Yes`) seats: whenever 0 < unseated live gamepads <= empty open seats
        //        (filtering to `DeviceKind::Gamepad` and skipping ambiguous XInput+HID twin
        //        pairs). When fewer gamepads than seats exist (`M < N`), seats are marked
        //        `tentative` so typing on KB/M first migrates the untouched pad to the next
        //        open seat without a misleading boot toast.
        let has_empty_open = !self.open.is_empty()
            && self.scanned()
            && (0..self.seats.len()).any(|k| {
                self.open.get(k) == Some(&Open::Yes)
                    && self.pins.get(k).is_none_or(Option::is_none)
                    && self.seats.get(k).is_some_and(Option::is_none)
            });
        if has_empty_open {
            let has_builtin_deck = live.iter().any(|l| is_steam_deck_builtin(&l.name));
            let has_physical_hid = live
                .iter()
                .any(|l| matches!(l.id, Seat::Device { .. }) && !is_steam_virtual_pad(&l.name));
            // Skip Steam Input virtual pads (`28de:11ff`) during boot pre-seating when the
            // built-in Deck pad (`28de:1205`) is present (so `28de:1205` takes Seat 0 and
            // hands off on first input) or on non-SteamOS hosts alongside physical pads.
            // On SteamOS when Steam Input suppresses `28de:1205` and exposes the Deck only
            // as `28de:11ff`, keep `28de:11ff` eligible so it takes Seat 0 (priority 1)
            // ahead of external TV controllers (priority 2) instead of giving Seat 0 away.
            let skip_steam_vpad =
                has_builtin_deck || (has_physical_hid && !peerparty_rt::steamos::is_steamos());
            let empty_explicit: Vec<usize> = (0..self.seats.len())
                .filter(|&k| {
                    self.explicit_pads.get(k) == Some(&true)
                        && self.open.get(k) == Some(&Open::Yes)
                        && self.pins.get(k).is_none_or(Option::is_none)
                        && self.seats.get(k).is_some_and(Option::is_none)
                })
                .collect();
            if !empty_explicit.is_empty() {
                let mut unseated: Vec<&Live> = live
                    .iter()
                    .filter(|l| {
                        self.seat_of(&l.id).is_none()
                            && !self.pinned_to_open_seat(l.pin)
                            && !(skip_steam_vpad && is_steam_virtual_pad(&l.name))
                            && !self
                                .known
                                .iter()
                                .any(|k| k.id.same(&l.id) && k.twin_of.is_some())
                    })
                    .collect();
                if unseated.len() > 1 {
                    unseated.sort_by_key(|l| boot_seat_priority(&l.name));
                }
                if !unseated.is_empty() && unseated.len() <= empty_explicit.len() {
                    let count = unseated.len();
                    for (seat_idx, l) in empty_explicit.into_iter().zip(unseated) {
                        if let Some(slot) = self.seats.get_mut(seat_idx) {
                            *slot = Some(l.id.clone());
                        }
                        if let Some(slot) = self.tentative.get_mut(seat_idx) {
                            *slot = false;
                        }
                        self.clear_claim_press(seat_idx);
                        self.newly_seated.push((seat_idx, l.name.to_string()));
                    }
                    self.notes.push(format!("input: pre-seated {count} controller(s) into explicit controller seat(s) at boot"));
                } else if !unseated.is_empty() && !self.preseat_defer_logged {
                    self.preseat_defer_logged = true;
                    self.notes.push(format!(
                        "input: boot pre-seating deferred ({} unseated controllers > {} explicit seats; press a button to claim)",
                        unseated.len(),
                        empty_explicit.len()
                    ));
                }
            }
            let empty_auto: Vec<usize> = (0..self.seats.len())
                .filter(|&k| {
                    self.explicit_pads.get(k) != Some(&true)
                        && self.open.get(k) == Some(&Open::Yes)
                        && self.pins.get(k).is_none_or(Option::is_none)
                        && self.seats.get(k).is_some_and(Option::is_none)
                })
                .collect();
            if !empty_auto.is_empty() {
                let mut unseated: Vec<&Live> = live
                    .iter()
                    .filter(|l| {
                        l.kind == DeviceKind::Gamepad
                            && self.seat_of(&l.id).is_none()
                            && !self.pinned_to_open_seat(l.pin)
                            && !(skip_steam_vpad && is_steam_virtual_pad(&l.name))
                            && !self
                                .known
                                .iter()
                                .any(|k| k.id.same(&l.id) && k.twin_of.is_some())
                    })
                    .collect();
                if unseated.len() > 1 {
                    unseated.sort_by_key(|l| boot_seat_priority(&l.name));
                }
                let has_xinput = unseated
                    .iter()
                    .any(|l| matches!(l.id, Seat::XInput(_) | Seat::Wgi(_)));
                let has_non_xbox_hid = unseated
                    .iter()
                    .any(|l| matches!(l.id, Seat::Device { .. }) && l.style != Style::Xbox);
                let ambiguous_twin_pair = has_xinput && has_non_xbox_hid;
                if !unseated.is_empty()
                    && unseated.len() <= empty_auto.len()
                    && !ambiguous_twin_pair
                {
                    let count = unseated.len();
                    let empty_len = empty_auto.len();
                    let is_tentative = count < empty_len;
                    for (seat_idx, l) in empty_auto.into_iter().zip(unseated) {
                        if let Some(slot) = self.seats.get_mut(seat_idx) {
                            *slot = Some(l.id.clone());
                        }
                        if let Some(slot) = self.tentative.get_mut(seat_idx) {
                            *slot = is_tentative;
                        }
                        self.clear_claim_press(seat_idx);
                        if !is_tentative {
                            self.newly_seated.push((seat_idx, l.name.to_string()));
                        }
                    }
                    if is_tentative {
                        self.notes.push(format!(
                            "input: tentatively pre-seated {count} gamepad(s) into {empty_len} open Auto seat(s) at boot (deferring confirmation until first input)"
                        ));
                    } else {
                        self.notes.push(format!("input: pre-seated {count} controller(s) at boot (matches {count} open seat(s))"));
                    }
                }
            }
        }
        // When a button went down or a stick/trigger crossed into use on each, before
        // anything is decided: a pad and its twin move in the same poll, or one poll apart.
        let polls = self.polls;
        for l in live {
            if let Some(k) = self.known.iter_mut().find(|k| k.id.same(&l.id))
                && ((l.state.buttons & !k.buttons != 0) || (l.state.in_use() && !k.used))
            {
                k.active_at = polls;
            }
        }
        let known = |me: &Pads, id: &Seat| me.known.iter().position(|k| k.id.same(id));
        for l in live {
            let Some(i) = known(self, &l.id) else {
                continue;
            };
            let (prev_buttons, prev_used, twin_of) = match self.known.get(i) {
                Some(k) => (k.buttons, k.used, k.twin_of.clone()),
                None => continue,
            };
            let fresh_button = l.state.buttons & !prev_buttons != 0;
            if let Some(of) = twin_of {
                self.twin(i, l, &of, live);
            } else if ((l.state.in_use() && !prev_used) || fresh_button)
                && self.seat_of(&l.id).is_none()
                && !self.pinned_to_open_seat(l.pin)
            {
                self.first_use(i, l, live);
            } else if l.state.in_use()
                && let Some(seat_idx) = self.seat_of(&l.id)
                && self.tentative.get(seat_idx) == Some(&true)
            {
                if let Some(slot) = self.tentative.get_mut(seat_idx) {
                    *slot = false;
                }
                self.newly_confirmed.push((seat_idx, l.name.to_string()));
                self.notes.push(format!(
                    "input: {} confirmed tentative seat {seat_idx} on first input",
                    l.name
                ));
            }
            if let Some(k) = self.known.get_mut(i) {
                k.used = l.state.in_use();
                k.buttons = l.state.buttons;
            }
        }
    }

    /// Controller `known[i]` (`l`) started being used and holds no seat: it's another
    /// controller's twin, or it takes a seat if one is open.
    pub(super) fn first_use(&mut self, i: usize, l: &Live, live: &[Live]) {
        let polls = self.polls;
        // The same pad seen twice (a remapper's virtual pad beside the real one, or a WGI
        // mirror beside an XInput slot): moved with a controller that holds a seat, with
        // matching buttons or sticks/triggers. Two distinct XInput slots are separate
        // controllers and are never twinned with each other.
        let partner = live.iter().find(|o| {
            !o.id.same(&l.id)
                && !matches!((&l.id, &o.id), (Seat::XInput(_), Seat::XInput(_)))
                && self.seat_of(&o.id).is_some()
                && state_alike(o.state, l.state)
                && self
                    .known
                    .iter()
                    .any(|k| k.id.same(&o.id) && k.twin_of.is_none() && k.active_at + 1 >= polls)
        });
        if let Some(o) = partner {
            if let Some(k) = self.known.get_mut(i) {
                k.twin_of = Some(o.id.clone());
                k.disagrees = 0;
            }
            self.notes.push(format!(
                "input: {} went down with {} (matching input at the same moment): one pad seen twice (a controller app's virtual pad beside the real one), so it takes no seat of its own",
                l.name, o.name
            ));
            return;
        }
        // When Steam Input in Desktop Mode takes over the Steam Deck's built-in controller
        // (`28de:1205`), it mutes the raw `hid-steam` device and emits gamepad events on a
        // virtual Xbox 360 pad (`28de:11ff`). If `28de:1205` is still present, unpinned,
        // and never sent any input, hand its seat over to `28de:11ff` before taking a
        // separate empty seat.
        let muted_deck_seat = if is_steam_virtual_pad(&l.name) {
            (0..self.seats.len()).find(|&k| {
                self.open.get(k) == Some(&Open::Yes)
                    && self.pins.get(k).is_none_or(Option::is_none)
                    && self.seats.get(k).and_then(Option::as_ref).is_some_and(|s| {
                        live.iter().any(|lv| lv.id.same(s))
                            && self.known.iter().any(|kn| {
                                kn.id.same(s)
                                    && is_steam_deck_builtin(&kn.name)
                                    && kn.active_at == 0
                            })
                    })
            })
        } else {
            None
        };
        let Some(k) = muted_deck_seat.or_else(|| self.free_seat(live, l.pin)) else {
            if !self.open.is_empty() {
                self.notes.push(format!("input: {} was used, but no player's seat is open for a controller: it works the focused player's overlay only", l.name));
            }
            return;
        };
        if let Some(old) = self.seats.get_mut(k).and_then(Option::take) {
            let name = self.name_of(Some(&old));
            if muted_deck_seat == Some(k) {
                self.notes.push(format!("input: seat {k}'s controller ({name}) is quiet under Steam Input, so {} takes it", l.name));
            } else {
                self.notes.push(format!(
                    "input: seat {k}'s controller ({name}) is away, so {} takes it",
                    l.name
                ));
            }
        }
        if let Some(slot) = self.seats.get_mut(k) {
            *slot = Some(l.id.clone());
        }
        if self.claim_press.len() <= k {
            self.claim_press.resize(k + 1, None);
        }
        if self.tentative.len() <= k {
            self.tentative.resize(k + 1, false);
        }
        if let Some(slot) = self.tentative.get_mut(k) {
            *slot = false;
        }
        if let Some(slot) = self.claim_press.get_mut(k) {
            *slot = (l.state.buttons != 0).then(Instant::now);
        }
        self.newly_seated.push((k, l.name.to_string()));
    }

    /// Twin `known[i]` (`l`) of controller `of`: it takes `of`'s seat when `of` goes
    /// (the remapper closed), and is a controller of its own again once it has
    /// disagreed with `of` for a while.
    pub(super) fn twin(&mut self, i: usize, l: &Live, of: &Seat, live: &[Live]) {
        let Some(o) = live.iter().find(|o| o.id.same(of)) else {
            if let Some(k) = self.known.get_mut(i) {
                k.twin_of = None;
            }
            if let Some(k) = self.seat_of(of) {
                if let Some(slot) = self.seats.get_mut(k) {
                    *slot = Some(l.id.clone());
                }
                self.clear_claim_press(k);
                self.notes.push(format!(
                    "input: {} went away; {}, the same pad seen twice, keeps its seat {k}",
                    self.name_of(Some(of)),
                    l.name
                ));
            }
            return;
        };
        let Some(k) = self.known.get_mut(i) else {
            return;
        };
        if l.state.in_use() && !state_alike(l.state, o.state) {
            k.disagrees += 1;
        } else if l.state.in_use() {
            k.disagrees = 0;
        }
        if k.disagrees >= TWIN_DISAGREES {
            k.twin_of = None;
            k.disagrees = 0;
            self.notes.push(format!("input: {} isn't {} seen twice after all (their inputs differ): it takes a seat of its own at its next use", l.name, o.name));
        }
    }
}

fn contains_ascii_icase(haystack: &str, needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle))
}

/// Whether `name` identifies the Steam Deck's built-in physical controller (`28de:1205`).
fn is_steam_deck_builtin(name: &str) -> bool {
    contains_ascii_icase(name, b"28de:1205") || contains_ascii_icase(name, b"steam deck")
}

/// Whether `name` identifies a Steam Input virtual Xbox 360 gamepad (`28de:11ff`).
fn is_steam_virtual_pad(name: &str) -> bool {
    contains_ascii_icase(name, b"28de:11ff")
}

/// Boot pre-seating priority: keeps the handheld's built-in controller (`28de:1205`) on
/// Seat 0 (Player 1, built-in screen) ahead of Steam virtual pads (`28de:11ff`) and
/// external controllers (e.g. DualSense / Xbox on the TV).
fn boot_seat_priority(name: &str) -> u8 {
    if is_steam_deck_builtin(name) {
        0
    } else if is_steam_virtual_pad(name) {
        1
    } else {
        2
    }
}

#[cfg_attr(
    not(windows),
    expect(dead_code, reason = "used only on Windows targets")
)]
pub(super) fn clear_claim_press_for_slot(
    seats: &[Option<Seat>],
    claim_press: &mut [Option<Instant>],
    slot: u32,
) {
    for (k, s) in seats.iter().enumerate() {
        if matches!(s, Some(Seat::XInput(x)) if *x == slot)
            && let Some(c) = claim_press.get_mut(k)
        {
            *c = None;
        }
    }
}

/// Stable non-zero pin key for a HID / evdev device: its unique `Hid::key`, else a
/// 64-bit FNV-1a hash of its vendor, product, and path.
pub(super) fn hid_pin_key(h: &Hid, all: &[Hid]) -> u64 {
    let k = h.key(all);
    if k != 0 {
        return k;
    }
    let hash = peerparty_base::hash::fnv1a64(
        format!("hid-path:{:04x}:{:04x}:{}", h.vid, h.pid, h.path).as_bytes(),
    );
    hash.max(1)
}

/// A HID (evdev) device's seat: its path, and its serial's key unless another device
/// that's there has the same one (identical pads with one serial number).
pub(super) fn device_seat(h: &Hid, all: &[Hid]) -> Seat {
    let shared = all.iter().any(|o| {
        !Arc::ptr_eq(&o.alive, &h.alive)
            && o.alive.load(Ordering::Relaxed)
            && o.serial_key == h.serial_key
    });
    Seat::Device {
        path: Arc::from(h.path.as_str()),
        serial: if shared { 0 } else { h.serial_key },
    }
}

/// Zero-allocation equivalent of `device_seat(h, all).same(seat)`.
pub(super) fn same_device_seat(h: &Hid, all: &[Hid], seat: &Seat) -> bool {
    let Seat::Device { path, serial } = seat else {
        return false;
    };
    if h.path.as_str() == path.as_ref() {
        return true;
    }
    if *serial == 0 || h.serial_key != *serial {
        return false;
    }
    !all.iter().any(|o| {
        !Arc::ptr_eq(&o.alive, &h.alive)
            && o.alive.load(Ordering::Relaxed)
            && o.serial_key == h.serial_key
    })
}
