//! Consolidated process-global state for the GameInput hooks.
//!
//! ## Lock discipline
//! - `DETOURS` holds process-lifetime detour slots, hook installation busy/tried flags, and
//!   discovered v0..v3 vtable pointers (`prev_vtables`).
//! - `STATE` holds all mutable runtime state. Locks are ordered strictly as:
//!   1. `device_relays` -> `DeviceRelay::{in_flight, announced}` -> `own` (leaf)
//!   2. `seen_devices` -> `own` (leaf)
//!   3. `own`, `held`, `relays`, `pnp_keys`, and `probe.seq` are leaf locks (never acquire
//!      another `GameInputState` lock while holding one).
//! - `COM` `Release` calls and user callbacks are always invoked *outside* locks (`AddRef` may
//!   be called under `held`, `seen_devices`, or `DeviceRelay::announced` to pin a reference
//!   before dropping the lock).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use peerparty_base::seqlock::SeqLock;
use peerparty_base::sync::{Condvar, traced::Mutex};
use peerparty_protocol::input_shm::InputSnapshot;

use super::super::{Policy, Slots, policy, release};
use super::abi::{
    Create, Current, Initialize, KEYBOARD, MOUSE, Next, Register, RegisterDevice, RegisterDeviceV4,
    RegisterV0, Rumble, StopCallback, Unregister, UnregisterV0, add_ref,
};

pub(super) const PREV_VTABLES_FAST: usize = 8;
pub(super) const MAX_PNP_KEYS: usize = 32;
pub(super) const PNP_KEYS_FAST: usize = 4;

/// Process-lifetime GameInput detour slots and discovered vtable metadata.
pub(super) struct GameInputDetours {
    pub(super) create: Slots<Create, 2>,
    pub(super) initialize: Slots<Initialize, 2>,
    pub(super) busy: AtomicBool,
    pub(super) current: Slots<Current, 8>,
    pub(super) next: Slots<Next, 8>,
    pub(super) register_v0: Slots<RegisterV0, 2>,
    pub(super) register: Slots<Register, 8>,
    pub(super) register_device: Slots<RegisterDevice, 8>,
    pub(super) register_device_v4: Slots<RegisterDeviceV4, 4>,
    pub(super) stop_callback: Slots<StopCallback, 8>,
    pub(super) unregister_v0: Slots<UnregisterV0, 2>,
    pub(super) unregister: Slots<Unregister, 8>,
    pub(super) rumble: Slots<Rumble, 2>,
    pub(super) rumble_tried: AtomicBool,
    /// Lock-free fast-path cache of the first `PREV_VTABLES_FAST` entries in `prev_vtables`.
    pub(super) prev_vtables_fast: [AtomicUsize; PREV_VTABLES_FAST],
    pub(super) prev_vtables_overflow: AtomicBool,
    /// The vtables of the v0..v4 interfaces found (`GetPreviousReading` is at slot 6 there).
    pub(super) prev_vtables: Mutex<Vec<usize>>,
}

impl GameInputDetours {
    const fn new() -> Self {
        Self {
            create: Slots::new(),
            initialize: Slots::new(),
            busy: AtomicBool::new(false),
            current: Slots::new(),
            next: Slots::new(),
            register_v0: Slots::new(),
            register: Slots::new(),
            register_device: Slots::new(),
            register_device_v4: Slots::new(),
            stop_callback: Slots::new(),
            unregister_v0: Slots::new(),
            unregister: Slots::new(),
            rumble: Slots::new(),
            rumble_tried: AtomicBool::new(false),
            prev_vtables_fast: [const { AtomicUsize::new(0) }; PREV_VTABLES_FAST],
            prev_vtables_overflow: AtomicBool::new(false),
            prev_vtables: Mutex::new("input.gameinput.prev_vtables", Vec::new()),
        }
    }
}

pub(super) static DETOURS: GameInputDetours = GameInputDetours::new();

/// Readings that still reached the game while the overlay showed, per kind asked for
/// (keyboard, mouse, controllers; a mask naming two counts in both), and the last one
/// `current` handed out for each: the same reading handed out again isn't new input.
/// Read and reset by `take_reached` when the overlay hides.
pub(super) struct GameInputReached {
    counts: [AtomicU32; 3],
    last_handed: [AtomicUsize; 3],
}

impl GameInputReached {
    const fn new() -> Self {
        Self {
            counts: [const { AtomicU32::new(0) }; 3],
            last_handed: [const { AtomicUsize::new(0) }; 3],
        }
    }

    pub(super) fn note(&self, index: usize, reading: usize, newer_only: bool) {
        if let (Some(last), Some(count)) = (self.last_handed.get(index), self.counts.get(index))
            && !(newer_only && last.swap(reading, Ordering::Relaxed) == reading)
        {
            count.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(super) fn take(&self) -> [u32; 3] {
        self.last_handed
            .iter()
            .for_each(|l| l.store(0, Ordering::Relaxed));
        self.counts.each_ref().map(|c| c.swap(0, Ordering::Relaxed))
    }
}

/// Learned GameInput controller identities (`IUnknown` pointers) for this copy's current seat:
/// port 0 (`primary`) plus optional additional ports `1..8` (`extra`), each tracking a
/// consecutive-disagree counter for self-correction.
pub(super) struct OwnDevices {
    /// Port 0: `(seat_stamp, dev_id, disagrees)`.
    pub(super) primary: Option<(u64, usize, u32)>,
    /// Seat stamp for `extra`.
    pub(super) extra_stamp: u64,
    /// Additional ports `1..8`: `(port, dev_id, disagrees)`.
    pub(super) extra: Vec<(usize, usize, u32)>,
}

impl OwnDevices {
    const fn new() -> Self {
        Self {
            primary: None,
            extra_stamp: 0,
            extra: Vec::new(),
        }
    }

    pub(super) fn clear(&mut self) {
        self.primary = None;
        self.extra.clear();
    }

    pub(super) fn primary_for_seat(&self, stamp: u64) -> Option<usize> {
        self.primary.and_then(|(s, d, _)| (s == stamp).then_some(d))
    }

    pub(super) fn is_own(&self, stamp: u64, dev_id: usize) -> bool {
        if self.primary_for_seat(stamp) == Some(dev_id) {
            return true;
        }
        self.extra_stamp == stamp && self.extra.iter().any(|(_, d, _)| *d == dev_id)
    }

    pub(super) fn all_known(&self, stamp: u64, count: usize) -> bool {
        if self.primary_for_seat(stamp).is_none() {
            return false;
        }
        if count <= 1 {
            return true;
        }
        self.extra_stamp == stamp && self.extra.len() + 1 >= count
    }

    pub(super) fn any_known(&self, stamp: u64) -> bool {
        if self.primary_for_seat(stamp).is_some() {
            return true;
        }
        self.extra_stamp == stamp && !self.extra.is_empty()
    }

    pub(super) fn sync_extra_stamp(&mut self, stamp: u64) {
        if self.extra_stamp != stamp {
            self.extra_stamp = stamp;
            self.extra.clear();
        }
    }

    pub(super) fn extra_devices_for_seat(&self, stamp: u64) -> Vec<usize> {
        if self.extra_stamp == stamp {
            self.extra.iter().map(|&(_, d, _)| d).collect()
        } else {
            Vec::new()
        }
    }

    pub(super) fn learned_extra_ports_for_seat(&self, stamp: u64) -> Vec<usize> {
        if self.extra_stamp == stamp {
            self.extra.iter().map(|(p, _, _)| *p).collect()
        } else {
            Vec::new()
        }
    }
}

pub(super) struct Relay {
    pub(super) callback: usize,
    pub(super) context: usize,
    pub(super) kind: u32,
}

pub(super) fn relay_for(callback: usize, context: usize, kind: u32) -> usize {
    Box::into_raw(Box::new(Relay {
        callback,
        context,
        kind,
    })) as usize
}

/// A connected controller device seen by a device callback (held AddRef'd while connected
/// so it can be replayed once this copy's own controller is learnt or swapped).
pub(super) struct SeenDevice {
    pub(super) id: usize,
    pub(super) device: usize,
    pub(super) timestamp: u64,
    pub(super) status: u32,
}

/// A device callback the game registered via `RegisterDeviceCallback`.
/// Holds an `AddRef`'d reference to its `IGameInput` (`gi`) while registered so the probe
/// thread can safely inspect held devices; released when unregistered.
pub(super) struct DeviceRelay {
    pub(super) gi: usize,
    pub(super) callback: usize,
    pub(super) context: usize,
    pub(super) kind: u32,
    pub(super) status_filter: u32,
    /// `true` for GameInput v4+ (`DeviceCallbackV4` 4-arg signature).
    pub(super) is_v4: bool,
    pub(super) token: AtomicU64,
    pub(super) stopped: AtomicBool,
    pub(super) in_flight: Mutex<Vec<std::thread::ThreadId>>,
    pub(super) in_flight_cv: Condvar,
    /// Devices announced as connected to this relay: (dev_id, AddRef'd device, last status).
    pub(super) announced: Mutex<Vec<(usize, usize, u32)>>,
}

impl Drop for DeviceRelay {
    fn drop(&mut self) {
        let announced: Vec<(usize, usize, u32)> = self.announced.lock().drain(..).collect();
        for (_, dev, _) in announced {
            if dev != 0 {
                // SAFETY: `dev` is a live `IGameInputDevice` owned by `self.announced`.
                unsafe { release(dev) };
            }
        }
        if self.gi != 0 {
            // SAFETY: `self.gi` is a live `IGameInput` owned by `DeviceRelay`.
            unsafe { release(self.gi) };
        }
    }
}

pub(super) struct InFlight<'a>(&'a DeviceRelay);

impl<'a> InFlight<'a> {
    pub(super) fn enter(r: &'a DeviceRelay) -> Self {
        let mut g = r.in_flight.lock();
        g.push(std::thread::current().id());
        InFlight(r)
    }
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        let me = std::thread::current().id();
        let mut g = self.0.in_flight.lock();
        if let Some(pos) = g.iter().rposition(|id| *id == me) {
            g.swap_remove(pos);
        }
        self.0.in_flight_cv.notify_all();
    }
}

impl DeviceRelay {
    pub(super) fn wait_idle(&self) {
        let me = std::thread::current().id();
        let mut g = self.in_flight.lock();
        while g.iter().any(|id| *id != me) {
            g = g.wait(&self.in_flight_cv);
        }
    }

    pub(super) fn record_announced(&self, dev_id: usize, device: usize, status: u32) -> bool {
        let mut ann = self.announced.lock();
        if let Some(entry) = ann.iter_mut().find(|(id, _, _)| *id == dev_id) {
            entry.2 = status;
            false
        } else {
            // SAFETY: `device` is a live `IGameInputDevice` pointer being retained in `self.announced`.
            unsafe { add_ref(device) };
            ann.push((dev_id, device, status));
            true
        }
    }

    pub(super) fn take_announced(&self, dev_id: usize) -> Option<(usize, u32)> {
        let mut ann = self.announced.lock();
        ann.iter().position(|(id, _, _)| *id == dev_id).map(|k| {
            let (_, dev, st) = ann.swap_remove(k);
            (dev, st)
        })
    }
}

/// Wakes the background device probe when a controller is held back before `own` is known.
pub(super) struct ProbeWake {
    pub(super) started: AtomicBool,
    pub(super) seq: Mutex<u64>,
    pub(super) cv: Condvar,
}

impl ProbeWake {
    pub(super) const fn new() -> Self {
        Self {
            started: AtomicBool::new(false),
            seq: Mutex::new("input.gameinput.probe_seq", 0),
            cv: Condvar::new(),
        }
    }

    pub(super) fn seq(&self) -> u64 {
        *self.seq.lock()
    }

    pub(super) fn notify(&self) {
        let mut g = self.seq.lock();
        *g = g.wrapping_add(1);
        self.cv.notify_all();
    }

    /// Blocks until notified unless `notify()` already advanced `seq` past `seen_seq`.
    /// Returns `true` if the thread waited, `false` if a wakeup had already arrived.
    pub(super) fn wait_if_unchanged(&self, seen_seq: u64) -> bool {
        let g = self.seq.lock();
        if *g != seen_seq {
            return false;
        }
        drop(g.wait(&self.cv));
        true
    }
}

/// Held GameInput readings cached while input is blocked, with a monotonic epoch bumped
/// by `hidden()` so an in-flight `GetCurrentReading` call cannot cache a stale reading
/// after `hidden()` drains the cache—without re-entering `policy()` under `STATE.held`.
pub(super) struct HeldReadings {
    pub(super) epoch: u64,
    pub(super) entries: Vec<(u32, usize, usize)>,
}

impl HeldReadings {
    pub(super) const fn new() -> Self {
        Self {
            epoch: 0,
            entries: Vec::new(),
        }
    }

    pub(super) fn find(&self, kind: u32, device: usize) -> Option<usize> {
        self.entries
            .iter()
            .find_map(|(k, d, r)| (*k == kind && *d == device).then_some(*r))
    }

    /// Inserts `(kind, device, r)` only if `hidden()` has not advanced `epoch` since
    /// `seen_epoch` and no entry for `(kind, device)` is already cached.
    pub(super) fn insert_if_epoch(
        &mut self,
        seen_epoch: u64,
        kind: u32,
        device: usize,
        r: usize,
    ) -> bool {
        if self.epoch != seen_epoch || self.find(kind, device).is_some() {
            return false;
        }
        // SAFETY: `r` is a live `IGameInputReading` COM pointer being retained in `self.entries`.
        unsafe { add_ref(r) };
        self.entries.push((kind, device, r));
        true
    }

    /// Advances `epoch` and drains all cached readings for release outside the lock.
    pub(super) fn drain_and_bump(&mut self) -> Vec<(u32, usize, usize)> {
        self.epoch = self.epoch.wrapping_add(1);
        std::mem::take(&mut self.entries)
    }
}

/// Lock-free seqlock mirror of `OwnDevices::primary` (port 0) so steady-state polls avoid
/// locking `STATE.own`. Odd `seq` while updating; `dev == 0` when unset.
pub(super) struct OwnPrimaryCache {
    seq: AtomicU32,
    stamp: AtomicU64,
    dev: AtomicUsize,
}

impl OwnPrimaryCache {
    pub(super) const fn new() -> Self {
        Self {
            seq: AtomicU32::new(0),
            stamp: AtomicU64::new(0),
            dev: AtomicUsize::new(0),
        }
    }

    pub(super) fn write(&self, stamp: u64, dev: usize) {
        SeqLock::new(&self.seq).write(|| {
            self.stamp.store(stamp, Ordering::Relaxed);
            self.dev.store(dev, Ordering::Relaxed);
        });
    }

    pub(super) fn clear(&self) {
        self.write(0, 0);
    }

    /// Reads port 0 for `stamp` without locking. Returns `None` only on a concurrent torn
    /// write (caller should fall back to locking `STATE.own`), `Some(None)` when unset or
    /// for a different seat stamp, and `Some(Some(dev))` when matching `stamp`.
    pub(super) fn read_clean(&self, stamp: u64) -> Option<Option<usize>> {
        let (s, d) = SeqLock::new(&self.seq).read_once(false, |_| {
            (
                self.stamp.load(Ordering::Relaxed),
                self.dev.load(Ordering::Relaxed),
            )
        })?;
        Some((d != 0 && s == stamp).then_some(d))
    }
}

struct PnpKeySlot {
    seq: AtomicU32,
    id: AtomicUsize,
    /// `0` = empty, `1` = cached `None`, `2` = cached `Some(key)`.
    state: AtomicU8,
    key: AtomicU64,
}

impl PnpKeySlot {
    const fn new() -> Self {
        Self {
            seq: AtomicU32::new(0),
            id: AtomicUsize::new(0),
            state: AtomicU8::new(0),
            key: AtomicU64::new(0),
        }
    }

    fn read(&self, target_id: usize) -> Option<Option<u64>> {
        let (slot_id, state, key) = SeqLock::new(&self.seq).read_once(false, |_| {
            (
                self.id.load(Ordering::Relaxed),
                self.state.load(Ordering::Relaxed),
                self.key.load(Ordering::Relaxed),
            )
        })?;
        if state == 0 || slot_id != target_id {
            return None;
        }
        Some((state == 2).then_some(key))
    }

    fn write(&self, id: usize, key: Option<u64>) {
        SeqLock::new(&self.seq).write(|| {
            self.id.store(id, Ordering::Relaxed);
            match key {
                Some(k) => {
                    self.key.store(k, Ordering::Relaxed);
                    self.state.store(2, Ordering::Relaxed);
                }
                None => {
                    self.key.store(0, Ordering::Relaxed);
                    self.state.store(1, Ordering::Relaxed);
                }
            }
        });
    }

    fn clear(&self) {
        SeqLock::new(&self.seq).write(|| {
            self.state.store(0, Ordering::Relaxed);
            self.id.store(0, Ordering::Relaxed);
            self.key.store(0, Ordering::Relaxed);
        });
    }
}

/// Small lock-free seqlock slot cache in front of `STATE.pnp_keys`.
/// All mutations (`store`, `invalidate`, `clear`) MUST happen while holding `STATE.pnp_keys`.
pub(super) struct PnpKeyFastCache {
    slots: [PnpKeySlot; PNP_KEYS_FAST],
    next: AtomicUsize,
}

impl PnpKeyFastCache {
    pub(super) const fn new() -> Self {
        Self {
            slots: [const { PnpKeySlot::new() }; PNP_KEYS_FAST],
            next: AtomicUsize::new(0),
        }
    }

    pub(super) fn get(&self, id: usize) -> Option<Option<u64>> {
        for slot in &self.slots {
            if let Some(hit) = slot.read(id) {
                return Some(hit);
            }
        }
        None
    }

    pub(super) fn store(&self, id: usize, key: Option<u64>) {
        for slot in &self.slots {
            if slot.state.load(Ordering::Relaxed) != 0 && slot.id.load(Ordering::Relaxed) == id {
                slot.write(id, key);
                return;
            }
        }
        for slot in &self.slots {
            if slot.state.load(Ordering::Relaxed) == 0 {
                slot.write(id, key);
                return;
            }
        }
        let idx = self.next.fetch_add(1, Ordering::Relaxed) % PNP_KEYS_FAST;
        if let Some(slot) = self.slots.get(idx) {
            slot.write(id, key);
        }
    }

    pub(super) fn invalidate(&self, id: usize) {
        for slot in &self.slots {
            if slot.state.load(Ordering::Relaxed) != 0 && slot.id.load(Ordering::Relaxed) == id {
                slot.clear();
            }
        }
    }

    pub(super) fn clear(&self) {
        for slot in &self.slots {
            if slot.state.load(Ordering::Relaxed) != 0 {
                slot.clear();
            }
        }
    }
}

/// Consolidated runtime state for GameInput readings, callbacks, device learning, and probe.
pub(super) struct GameInputState {
    /// Readings held while blocked: (kind, device, reading, AddRef'd).
    pub(super) held: Mutex<HeldReadings>,
    /// Reading callbacks the game registered: (token, its relay, which `unregistered` frees).
    pub(super) relays: Mutex<Vec<(u64, usize)>>,
    /// Device callbacks the game registered: (raw Arc ptr passed to GameInput, Arc handle).
    pub(super) device_relays: Mutex<Vec<(usize, Arc<DeviceRelay>)>>,
    /// Connected controller devices seen in device callbacks.
    pub(super) seen_devices: Mutex<Vec<SeenDevice>>,
    /// Lock-free mirror of `own.primary` (port 0).
    pub(super) own_primary: OwnPrimaryCache,
    /// Learned controller identities for the current seat (port 0 and extra ports 1..8).
    pub(super) own: Mutex<OwnDevices>,
    /// Lock-free seqlock slot cache in front of `pnp_keys` (mutated only under `pnp_keys`).
    pub(super) pnp_keys_fast: PnpKeyFastCache,
    /// Bounded cache of `(dev_identity, pnp_key)` for KBM devices so high-rate readings
    /// avoid redundant `QueryInterface`/`GetPnpPath` calls.
    pub(super) pnp_keys: Mutex<Vec<(usize, Option<u64>)>>,
    /// Background device probe synchronization.
    pub(super) probe: ProbeWake,
    /// Overlay-visible reading reach counters.
    pub(super) reached: GameInputReached,
}

impl GameInputState {
    const fn new() -> Self {
        Self {
            held: Mutex::new("input.gameinput.held", HeldReadings::new()),
            relays: Mutex::new("input.gameinput.relays", Vec::new()),
            device_relays: Mutex::new("input.gameinput.device_relays", Vec::new()),
            seen_devices: Mutex::new("input.gameinput.seen_devices", Vec::new()),
            own_primary: OwnPrimaryCache::new(),
            own: Mutex::new("input.gameinput.own", OwnDevices::new()),
            pnp_keys_fast: PnpKeyFastCache::new(),
            pnp_keys: Mutex::new("input.gameinput.pnp_keys", Vec::new()),
            probe: ProbeWake::new(),
            reached: GameInputReached::new(),
        }
    }

    pub(super) fn invalidate_pnp_key(&self, dev_id: usize) {
        let mut cache = self.pnp_keys.lock();
        if let Some(k) = cache.iter().position(|(d, _)| *d == dev_id) {
            cache.swap_remove(k);
        }
        self.pnp_keys_fast.invalidate(dev_id);
    }

    pub(super) fn clear_pnp_keys(&self) {
        let mut cache = self.pnp_keys.lock();
        cache.clear();
        self.pnp_keys_fast.clear();
    }

    /// Resets mutable runtime state for test isolation, releasing any AddRef'd COM objects
    /// and freeing registered relay boxes/arcs outside locks.
    #[cfg(test)]
    pub(super) fn reset(&self) {
        let held: Vec<(u32, usize, usize)> =
            crate::input::lock_state(&self.held, "input.gameinput.held").drain_and_bump();
        for (_, _, r) in held {
            if r != 0 {
                // SAFETY: `r` is a live held `IGameInputReading` owned by `self.held`.
                unsafe { release(r) };
            }
        }
        {
            let mut own = crate::input::lock_state(&self.own, "input.gameinput.own");
            own.clear();
            own.extra_stamp = 0;
            self.own_primary.clear();
        }
        self.clear_pnp_keys();
        let seen: Vec<SeenDevice> = self.seen_devices.lock().drain(..).collect();
        for s in seen {
            if s.device != 0 {
                // SAFETY: `s.device` is a live AddRef'd `IGameInputDevice` owned by `self.seen_devices`.
                unsafe { release(s.device) };
            }
        }
        let dev_relays: Vec<(usize, Arc<DeviceRelay>)> =
            self.device_relays.lock().drain(..).collect();
        for (raw, arc) in dev_relays {
            arc.stopped.store(true, Ordering::Release);
            arc.wait_idle();
            // SAFETY: `raw` was produced by `Arc::into_raw` when registering the relay, and `wait_idle` has finished.
            drop(unsafe { Arc::from_raw(raw as *const DeviceRelay) });
            drop(arc);
        }
        let relays: Vec<(u64, usize)> = self.relays.lock().drain(..).collect();
        for (_, ptr) in relays {
            if ptr != 0 {
                // SAFETY: `ptr` was allocated by `Box::into_raw(Box::new(Relay { .. }))` when registering the relay.
                drop(unsafe { Box::from_raw(ptr as *mut Relay) });
            }
        }
        self.reached.take();
    }
}

pub(super) static STATE: GameInputState = GameInputState::new();

/// A reading of `kind` goes to the game: counted while the overlay shows. `newer_only`
/// (`current`, which a game polls every frame) counts a reading other than the last one
/// handed out for that kind: its address says, with no call into GameInput.
pub(super) fn note_reached(kind: u32, reading: usize, newer_only: bool) {
    if !crate::overlay::visible() || !matches!(policy(), Policy::BlockAll) {
        return;
    }
    for (i, asked) in [kind & KEYBOARD != 0, kind & MOUSE != 0, held_kind(kind)]
        .into_iter()
        .enumerate()
    {
        if asked {
            STATE.reached.note(i, reading, newer_only);
        }
    }
}

/// The counts of `note_reached` (keyboard, mouse, controllers) for the opening that ended;
/// the next starts from none.
pub(in crate::input) fn take_reached() -> [u32; 3] {
    STATE.reached.take()
}

/// Whether reads of `kind` are held back under `BlockAll` (anything but keyboard and
/// mouse alone; 0 is "any kind", so held).
pub(super) fn held_kind(kind: u32) -> bool {
    kind == 0 || kind & !(KEYBOARD | MOUSE) != 0
}

/// Whether `kind` should be held under `pol` (a split-screen copy's controller readings
/// are filtered by device instead: `own_reading`).
pub(super) fn should_hold_with(pol: &Policy, kind: u32) -> bool {
    match pol {
        Policy::PassThrough => false,
        Policy::BlockAll => held_kind(kind),
        Policy::Virtual(snap) => {
            if held_kind(kind) {
                return false;
            }
            let wants_kb = kind & KEYBOARD != 0;
            let wants_mouse = kind & MOUSE != 0;
            (wants_kb && !snap.keyboard.active) || (wants_mouse && !snap.mouse.active)
        }
    }
}

/// Whether `kind` should be held under the current `Policy` (a split-screen copy's
/// controller readings are filtered by device instead: `own_reading`).
pub(super) fn should_hold(kind: u32) -> bool {
    should_hold_with(&policy(), kind)
}

/// In a split-screen copy, the snapshot when `kind` reads controllers (their readings
/// are the copy's own device's alone).
pub(super) fn filtered_with(pol: &Policy, kind: u32) -> Option<&InputSnapshot> {
    match pol {
        Policy::Virtual(snap) if held_kind(kind) => {
            super::super::first_use(
                &super::super::GLOBALS.api_usage.gameinput,
                "GameInput controllers (its own device's readings only)",
            );
            Some(snap)
        }
        _ => None,
    }
}

/// In a split-screen copy with dedicated physical KBM (`device_key != 0`), the snapshot
/// when `kind` reads keyboard/mouse so only the seat's pinned physical device reaches it.
pub(super) fn filtered_kbm_with(pol: &Policy, kind: u32) -> Option<&InputSnapshot> {
    match pol {
        Policy::Virtual(snap) if !held_kind(kind) => {
            let filter_kb =
                kind & KEYBOARD != 0 && snap.keyboard.active && snap.keyboard.device_key != 0;
            let filter_mouse = kind & MOUSE != 0 && snap.mouse.active && snap.mouse.device_key != 0;
            (filter_kb || filter_mouse).then_some(snap)
        }
        _ => None,
    }
}
