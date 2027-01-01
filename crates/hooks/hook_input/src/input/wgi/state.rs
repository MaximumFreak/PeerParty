//! Consolidated process-global state for `Windows.Gaming.Input` hooks, controller
//! learning, axis rest tracking, weak-ref metadata caching, and routing tables.

use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

use crate::sys::detour::DetourSlot;
use peerparty_base::seqlock::SeqLock;
use peerparty_base::sync::traced;
use peerparty_protocol::input_shm::{InputSnapshot, VirtualPad};

use super::super::release;
use super::abi::{
    AddEventHandler, GamepadReading, GetVectorView, PutVibration, RawReading, RoGetFactory,
};
use crate::log;

pub(super) const GAMEPAD_BIT: u32 = 1;
pub(super) const RAW_BIT: u32 = 2;
pub(super) const NAV_BIT: u32 = 4;
pub(super) const ARCADE_BIT: u32 = 8;
pub(super) const FLIGHT_BIT: u32 = 16;
pub(super) const WHEEL_BIT: u32 = 32;

pub(super) const MAX_HELD_RAW: usize = 16;

/// Consecutive mismatched reads before a learnt WGI object is forgotten and re-learnt
/// (guards against two players pressing the same button at the exact same moment).
pub(super) const LEARNER_DISAGREES: u32 = 15;

pub(super) struct WgiDetours {
    pub(super) gamepad: DetourSlot<GamepadReading>,
    pub(super) raw: DetourSlot<RawReading>,
    pub(super) vibration: DetourSlot<PutVibration>,
    pub(super) nav: DetourSlot<GamepadReading>,
    pub(super) arcade: DetourSlot<GamepadReading>,
    pub(super) flight: DetourSlot<GamepadReading>,
    pub(super) wheel: DetourSlot<GamepadReading>,
    pub(super) ro_factory: DetourSlot<RoGetFactory>,
    pub(super) get_gamepads: DetourSlot<GetVectorView>,
    pub(super) get_raws: DetourSlot<GetVectorView>,
    pub(super) get_navs: DetourSlot<GetVectorView>,
    pub(super) add_gamepad_added: DetourSlot<AddEventHandler>,
    pub(super) add_raw_added: DetourSlot<AddEventHandler>,
    pub(super) add_nav_added: DetourSlot<AddEventHandler>,
}

impl WgiDetours {
    const fn new() -> Self {
        Self {
            gamepad: DetourSlot::new(),
            raw: DetourSlot::new(),
            vibration: DetourSlot::new(),
            nav: DetourSlot::new(),
            arcade: DetourSlot::new(),
            flight: DetourSlot::new(),
            wheel: DetourSlot::new(),
            ro_factory: DetourSlot::new(),
            get_gamepads: DetourSlot::new(),
            get_raws: DetourSlot::new(),
            get_navs: DetourSlot::new(),
            add_gamepad_added: DetourSlot::new(),
            add_raw_added: DetourSlot::new(),
            add_nav_added: DetourSlot::new(),
        }
    }
}

/// Packed atomic coordination state for the `peerparty-wgi` background probe thread:
/// - bit 0: `BUSY` — a background probe thread is currently running
/// - bit 1: `SETTLED` — WGI statics are armed and the settle window completed with no pads
/// - bits 2..64: monotonic `device_epoch` incremented on `devices_changed()`
///
/// Packing all three into one `AtomicU64` lets `DoneStaticsSettled` set `SETTLED` and
/// clear `BUSY` in a single compare-and-exchange guarded by `device_epoch`, eliminating
/// the race where a concurrent `devices_changed()` could be clobbered or dropped between
/// separate `device_epoch`, `settled`, and `busy` atomics.
pub(super) struct PollState(AtomicU64);

impl PollState {
    const BUSY: u64 = 1 << 0;
    const SETTLED: u64 = 1 << 1;
    const EPOCH_SHIFT: u32 = 2;
    const EPOCH_STEP: u64 = 1 << Self::EPOCH_SHIFT;

    pub(super) const fn new() -> Self {
        Self(AtomicU64::new(0))
    }

    pub(super) fn epoch(&self) -> u64 {
        self.0.load(Ordering::Acquire) >> Self::EPOCH_SHIFT
    }

    #[cfg(test)]
    pub(super) fn is_busy(&self) -> bool {
        self.0.load(Ordering::Acquire) & Self::BUSY != 0
    }

    #[cfg(test)]
    pub(super) fn is_settled(&self) -> bool {
        self.0.load(Ordering::Acquire) & Self::SETTLED != 0
    }

    /// Atomically advances `device_epoch` and clears `SETTLED`, leaving `BUSY` intact.
    pub(super) fn mark_devices_changed(&self) {
        let mut cur = self.0.load(Ordering::Acquire);
        loop {
            let next = (cur & !Self::SETTLED).wrapping_add(Self::EPOCH_STEP);
            match self
                .0
                .compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return,
                Err(actual) => cur = actual,
            }
        }
    }

    /// Atomically claims `BUSY` if `should_spawn(settled)` is true and no worker is active,
    /// returning the current `device_epoch` for the new worker pass.
    pub(super) fn try_begin_install(&self, should_spawn: impl Fn(bool) -> bool) -> Option<u64> {
        let mut cur = self.0.load(Ordering::Acquire);
        loop {
            let busy = cur & Self::BUSY != 0;
            let settled = cur & Self::SETTLED != 0;
            if busy || !should_spawn(settled) {
                return None;
            }
            let next = cur | Self::BUSY;
            match self
                .0
                .compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return Some(cur >> Self::EPOCH_SHIFT),
                Err(actual) => cur = actual,
            }
        }
    }

    /// Atomically marks `SETTLED` and clears `BUSY` if `device_epoch` still equals
    /// `expected_epoch`. If `devices_changed()` bumped the epoch concurrently, leaves
    /// `BUSY` held and `SETTLED` false and returns `Err(current_epoch)` so the worker
    /// continues probing the new epoch.
    pub(super) fn try_finish_settled(&self, expected_epoch: u64) -> Result<(), u64> {
        let mut cur = self.0.load(Ordering::Acquire);
        loop {
            let cur_epoch = cur >> Self::EPOCH_SHIFT;
            if cur_epoch != expected_epoch {
                return Err(cur_epoch);
            }
            let next = (cur & !Self::BUSY) | Self::SETTLED;
            match self
                .0
                .compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return Ok(()),
                Err(actual) => cur = actual,
            }
        }
    }

    /// Clears `BUSY` while preserving `SETTLED` and `device_epoch`.
    pub(super) fn clear_busy(&self) {
        self.0.fetch_and(!Self::BUSY, Ordering::AcqRel);
    }

    /// Resets session fields (`SETTLED` and `device_epoch`) for test isolation while
    /// preserving `BUSY` (process-lifetime worker state).
    #[cfg(test)]
    pub(super) fn reset_session(&self) {
        let mut cur = self.0.load(Ordering::Acquire);
        loop {
            let next = cur & Self::BUSY;
            match self
                .0
                .compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return,
                Err(actual) => cur = actual,
            }
        }
    }
}

pub(super) struct WgiCounters {
    /// Which of the hooks are in (a slot taken whose hook couldn't be switched on isn't).
    pub(super) enabled: AtomicU32,
    pub(super) tried: AtomicU32,
    pub(super) reads: AtomicU32,
    pub(super) poll: PollState,
}

impl WgiCounters {
    const fn new() -> Self {
        Self {
            enabled: AtomicU32::new(0),
            tried: AtomicU32::new(0),
            reads: AtomicU32::new(0),
            poll: PollState::new(),
        }
    }
}

/// How often an axis was seen in each twentieth of its range (0..=1).
#[derive(Clone, Copy, Default)]
pub(super) struct Rest {
    bins: [u16; 21],
}

impl Rest {
    fn bin(v: f64) -> usize {
        (v.clamp(0.0, 1.0) * 20.0).round() as usize
    }

    pub(super) fn saw(&mut self, v: f64) {
        let idx = Self::bin(v);
        if self.bins.get(idx).copied() == Some(u16::MAX) {
            for x in &mut self.bins {
                *x /= 2;
            }
        }
        if let Some(bin) = self.bins.get_mut(idx) {
            *bin += 1;
        }
    }

    pub(super) fn rest(&self) -> Option<f64> {
        let total: u32 = self.bins.iter().map(|&b| u32::from(b)).sum();
        if total < 120 {
            return None;
        }
        let (i, _) = self.bins.iter().enumerate().max_by_key(|(_, b)| **b)?;
        Some(i as f64 / 20.0)
    }
}

pub(super) fn held_axis(rest: Option<f64>, at_open: f64) -> f64 {
    match rest {
        Some(r) => r,
        None if (at_open - 0.5).abs() < 0.15 => 0.5,
        None => at_open,
    }
}

/// Cached identity metadata for an `IRawGameController` COM object pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct RawMeta {
    pub(super) vid: u16,
    pub(super) pid: u16,
    /// Stable WGI device ID (`wgi_stable_id` of `NonRoamableId`).
    pub(super) wgi_id: u64,
    /// `hid_instance_key` extracted from `NonRoamableId` when it carries a HID path (`0` if unavailable).
    pub(super) hid_inst: u64,
}

struct RawMetaEntry {
    raw: usize,
    /// Owned `IWeakReference*` for `raw`: does not keep the controller alive, and
    /// resolves to null once the original COM instance is destroyed so pointer reuse
    /// (ABA) across disconnect/reconnect cannot return stale metadata.
    weak_ref: usize,
    meta: Option<RawMeta>,
}

pub(super) struct RawMetaCache {
    entries: traced::Mutex<Vec<RawMetaEntry>>,
}

impl RawMetaCache {
    pub(super) const fn new() -> Self {
        Self {
            entries: traced::Mutex::new("input.wgi.raw_meta", Vec::new()),
        }
    }

    pub(super) fn get_or_query(
        &self,
        raw: usize,
        add_ref: impl Fn(usize),
        is_alive: impl Fn(usize) -> bool,
        release_weak: impl Fn(usize),
        get_weak: impl Fn(usize) -> usize,
        query: impl Fn(usize) -> Option<RawMeta>,
    ) -> Option<RawMeta> {
        if raw == 0 {
            return None;
        }
        // Take a local strong ref to the cached `IWeakReference` under the lock, then
        // run `Resolve`/`Release` outside the lock so no blocking or re-entrant COM call
        // executes while holding `entries`.
        let cached = {
            let entries = super::super::lock_state(&self.entries, "wgi::raw_meta");
            entries.iter().find(|e| e.raw == raw).map(|e| {
                add_ref(e.weak_ref);
                (e.weak_ref, e.meta)
            })
        };
        if let Some((weak_ref, meta)) = cached {
            if is_alive(weak_ref) {
                release_weak(weak_ref);
                return meta;
            }
            // Keep `weak_ref` alive across removal so its address cannot be reused by a
            // concurrent insert before we match `e.weak_ref == weak_ref`.
            let stale = {
                let mut entries = super::super::lock_state(&self.entries, "wgi::raw_meta");
                entries
                    .iter()
                    .position(|e| e.raw == raw && e.weak_ref == weak_ref)
                    .map(|idx| entries.remove(idx).weak_ref)
            };
            release_weak(weak_ref);
            if let Some(wr) = stale {
                release_weak(wr);
            }
        }

        let meta = query(raw);
        let weak_ref = get_weak(raw);
        if weak_ref != 0 {
            let evicted = {
                let mut entries = super::super::lock_state(&self.entries, "wgi::raw_meta");
                let ev = if let Some(idx) = entries.iter().position(|e| e.raw == raw) {
                    Some(entries.remove(idx).weak_ref)
                } else if entries.len() >= 32 {
                    Some(entries.remove(0).weak_ref)
                } else {
                    None
                };
                entries.push(RawMetaEntry {
                    raw,
                    weak_ref,
                    meta,
                });
                ev
            };
            if let Some(wr) = evicted {
                release_weak(wr);
            }
        }
        meta
    }

    pub(super) fn clear(&self, release_weak: impl Fn(usize)) {
        let drained: Vec<usize> = {
            let mut entries = super::super::lock_state(&self.entries, "wgi::raw_meta");
            entries.drain(..).map(|e| e.weak_ref).collect()
        };
        for wr in drained {
            release_weak(wr);
        }
    }
}

/// The copy's own physical controller among one class's objects, learnt for one seat
/// (`super::super::seat_stamp`): the one whose buttons went down with the copy's
/// controller's, verified against ongoing reads so a coincidence self-corrects.
pub(super) struct Learner {
    what: &'static str,
    /// Lock-free seqlock mirror of `learnt`: odd `cached_gen` while updating,
    /// `cached_this == 0` when unlearnt.
    cached_gen: AtomicU32,
    cached_stamp: AtomicU64,
    cached_this: AtomicUsize,
    learnt: traced::Mutex<Option<(u64, usize, u32)>>,
}

impl Learner {
    pub(super) const fn new(what: &'static str) -> Self {
        Learner {
            what,
            cached_gen: AtomicU32::new(0),
            cached_stamp: AtomicU64::new(0),
            cached_this: AtomicUsize::new(0),
            learnt: traced::Mutex::new("input.wgi.learner", None),
        }
    }

    fn write_cache(&self, stamp: u64, this: usize) {
        SeqLock::new(&self.cached_gen).write(|| {
            self.cached_stamp.store(stamp, Ordering::Relaxed);
            self.cached_this.store(this, Ordering::Relaxed);
        });
    }

    /// Object `this` read `real` buttons while the copy's controller has `own` down.
    pub(super) fn learn(&self, this: usize, real: u32, own: u32) {
        let stamp = super::super::seat_stamp();
        let mut l = super::super::lock_state(&self.learnt, "wgi::learner");
        if let Some((s, d, ref mut disagrees)) = *l
            && s == stamp
        {
            if d == this {
                if (real != 0 || own != 0) && real != own {
                    *disagrees += 1;
                    if *disagrees >= LEARNER_DISAGREES {
                        log!(
                            "input: Windows.Gaming.Input {} {this:#x} disagreed with this copy's controller ({LEARNER_DISAGREES} reads): forgetting and re-learning",
                            self.what
                        );
                        *l = None;
                        self.write_cache(0, 0);
                    }
                } else if own != 0 && real == own {
                    *disagrees = 0;
                }
            }
            return;
        }
        if own == 0 || real != own {
            return;
        }
        log!(
            "input: Windows.Gaming.Input {} {this:#x} is this copy's controller (its buttons went down with it)",
            self.what
        );
        *l = Some((stamp, this, 0));
        self.write_cache(stamp, this);
    }

    /// Whether `this` is the copy's own, once one is learnt for its seat.
    /// Lock-free on the hot path (WGI is polled at 1000+ Hz per controller).
    pub(super) fn is(&self, this: usize) -> Option<bool> {
        if let Some((d, s)) = SeqLock::new(&self.cached_gen).read_once(false, |_| {
            (
                self.cached_this.load(Ordering::Relaxed),
                self.cached_stamp.load(Ordering::Relaxed),
            )
        }) {
            return (d != 0 && s == super::super::seat_stamp()).then_some(d == this);
        }
        let l = *super::super::lock_state(&self.learnt, "wgi::learner");
        l.filter(|(s, _, _)| *s == super::super::seat_stamp())
            .map(|(_, d, _)| d == this)
    }

    pub(super) fn forget(&self) {
        let mut l = super::super::lock_state(&self.learnt, "wgi::learner");
        *l = None;
        self.write_cache(0, 0);
    }
}

/// Consolidated process-global state for the Windows.Gaming.Input hook layer.
///
/// # Lock discipline
/// - **`axes` before `rest`**: `raw_reading` holds `axes` while locking `rest`; never
///   acquire `axes` while holding `rest`.
/// - **`raw_meta` never crosses COM**: `RawMetaCache::get_or_query` takes a local
///   `IWeakReference::AddRef` under its lock and releases the lock before calling
///   `Resolve`, `Release`, `GetWeakReference`, or `query_raw_meta`.
/// - **Leaf locks**: `one`, `nav_one`, `multi_gamepads`, `stamps`, and each
///   `Learner::learnt` are leaf locks and must never be nested with any other WGI lock.
const MULTI_GAMEPAD_TTL: std::time::Duration = std::time::Duration::from_secs(2);
const MULTI_GAMEPAD_REFRESH_MS: u64 = 100;

fn coarse_ms() -> u64 {
    #[cfg(windows)]
    {
        // SAFETY: `GetTickCount64` takes no arguments and reads kernel-shared tick time.
        unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() }
    }
    #[cfg(not(windows))]
    {
        static BASE: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        BASE.get_or_init(std::time::Instant::now)
            .elapsed()
            .as_millis() as u64
    }
}

/// Bit-exact pack of the `VirtualPad` fields compared by [`stamp`].
#[inline]
fn pack_stamp_pad(pad: &VirtualPad) -> (u64, u64) {
    let lo = u64::from(pad.connected)
        | (u64::from(pad.buttons) << 1)
        | (u64::from(pad.left_trigger) << 33)
        | (u64::from(pad.right_trigger) << 41);
    let hi = u64::from(pad.thumb_lx.cast_unsigned())
        | (u64::from(pad.thumb_ly.cast_unsigned()) << 16)
        | (u64::from(pad.thumb_rx.cast_unsigned()) << 32)
        | (u64::from(pad.thumb_ry.cast_unsigned()) << 48);
    (lo, hi)
}

/// Lock-free 1-slot `SeqLock` mirror of the most recently polled gamepad stamp.
/// All writes and clears run while holding `WgiState::stamps`.
struct StampCache {
    seq: AtomicU32,
    this: AtomicUsize,
    lo: AtomicU64,
    hi: AtomicU64,
    ts: AtomicU64,
}

impl StampCache {
    const fn new() -> Self {
        Self {
            seq: AtomicU32::new(0),
            this: AtomicUsize::new(0),
            lo: AtomicU64::new(0),
            hi: AtomicU64::new(0),
            ts: AtomicU64::new(0),
        }
    }

    fn read(&self, this: usize, lo: u64, hi: u64) -> Option<u64> {
        let (c_this, c_lo, c_hi, c_ts) = SeqLock::new(&self.seq).read_once(false, |_| {
            (
                self.this.load(Ordering::Relaxed),
                self.lo.load(Ordering::Relaxed),
                self.hi.load(Ordering::Relaxed),
                self.ts.load(Ordering::Relaxed),
            )
        })?;
        (c_this == this && c_this != 0 && c_lo == lo && c_hi == hi).then_some(c_ts)
    }

    fn write(&self, this: usize, lo: u64, hi: u64, ts: u64) {
        SeqLock::new(&self.seq).write(|| {
            self.this.store(this, Ordering::Relaxed);
            self.lo.store(lo, Ordering::Relaxed);
            self.hi.store(hi, Ordering::Relaxed);
            self.ts.store(ts, Ordering::Relaxed);
        });
    }

    fn clear(&self) {
        self.write(0, 0, 0, 0);
    }
}

/// Lock-free 1-slot `SeqLock` cache throttling `assign_multi_gamepad` TTL refreshes to
/// roughly once per [`MULTI_GAMEPAD_REFRESH_MS`] when the active gamepad and seat are unchanged.
/// All writes and clears run while holding `WgiState::multi_gamepads`.
struct MultiGamepadCache {
    seq: AtomicU32,
    stamp: AtomicU64,
    this: AtomicUsize,
    port_count: AtomicUsize,
    port: AtomicUsize,
    last_refresh_ms: AtomicU64,
}

impl MultiGamepadCache {
    const fn new() -> Self {
        Self {
            seq: AtomicU32::new(0),
            stamp: AtomicU64::new(0),
            this: AtomicUsize::new(0),
            port_count: AtomicUsize::new(0),
            port: AtomicUsize::new(0),
            last_refresh_ms: AtomicU64::new(0),
        }
    }

    fn read(&self, stamp: u64, this: usize, port_count: usize, now_ms: u64) -> Option<usize> {
        let (c_stamp, c_this, c_count, c_port, c_ms) =
            SeqLock::new(&self.seq).read_once(false, |_| {
                (
                    self.stamp.load(Ordering::Relaxed),
                    self.this.load(Ordering::Relaxed),
                    self.port_count.load(Ordering::Relaxed),
                    self.port.load(Ordering::Relaxed),
                    self.last_refresh_ms.load(Ordering::Relaxed),
                )
            })?;
        (c_this == this
            && c_this != 0
            && c_stamp == stamp
            && c_count == port_count
            && now_ms.wrapping_sub(c_ms) < MULTI_GAMEPAD_REFRESH_MS)
            .then_some(c_port)
    }

    fn write(&self, stamp: u64, this: usize, port_count: usize, port: usize, now_ms: u64) {
        SeqLock::new(&self.seq).write(|| {
            self.stamp.store(stamp, Ordering::Relaxed);
            self.this.store(this, Ordering::Relaxed);
            self.port_count.store(port_count, Ordering::Relaxed);
            self.port.store(port, Ordering::Relaxed);
            self.last_refresh_ms.store(now_ms, Ordering::Relaxed);
        });
    }

    fn clear(&self) {
        self.write(0, 0, 0, 0, 0);
    }
}

pub(super) type MultiGamepadEntry = (usize, usize, std::time::Instant);

pub(super) type MultiGamepadMap =
    traced::Mutex<(u64, Vec<MultiGamepadEntry>, Option<std::time::Instant>)>;

/// - **Lock-free paths**: `detours` are write-once `OnceLock`s, `counters` are atomics,
///   and `Learner::is`, `stamp_cache`, and `multi_gamepad_cache` use seqlock fast paths.
pub(super) struct WgiState {
    pub(super) detours: WgiDetours,
    pub(super) counters: WgiCounters,
    pub(super) gamepads: Learner,
    pub(super) navs: Learner,
    pub(super) raws: Learner,
    /// The gamepad that carries a split-screen copy's controller, and when it was last read.
    pub(super) one: traced::Mutex<Option<(usize, std::time::Instant)>>,
    /// The UI navigation controller standing in for the copy's until its own is learnt.
    pub(super) nav_one: traced::Mutex<Option<(usize, std::time::Instant)>>,
    /// Multi-pad mapping from `IGamepad` COM object `this` -> `(port, last_read)` when a
    /// split-screen instance has >1 controllers assigned.
    pub(super) multi_gamepads: MultiGamepadMap,
    multi_gamepad_cache: MultiGamepadCache,
    /// Each gamepad's last reading handed out: `(gamepad, what it said, its timestamp)`.
    pub(super) stamps: traced::Mutex<Vec<(usize, VirtualPad, u64)>>,
    stamp_cache: StampCache,
    /// Raw controllers' axes when held, per controller (`MAX_HELD_RAW` of them at most),
    /// paired with the `rest_gen` at which `STATE.rest` was last folded in (`0` = unresolved).
    pub(super) axes: traced::Mutex<Vec<(usize, Vec<f64>, u64)>>,
    /// Where each raw controller's axes sit while passing through.
    pub(super) rest: traced::Mutex<Vec<(usize, Vec<Rest>)>>,
    /// Monotonic generation bumped when `rest` is updated or cleared (starts at 1 so 0 never matches).
    pub(super) rest_gen: AtomicU64,
    /// Weak-ref-validated metadata cache for `IRawGameController` COM pointers.
    pub(super) raw_meta: RawMetaCache,
}

impl WgiState {
    pub(super) const fn new() -> Self {
        Self {
            detours: WgiDetours::new(),
            counters: WgiCounters::new(),
            gamepads: Learner::new("gamepad"),
            navs: Learner::new("UI navigation controller"),
            raws: Learner::new("raw controller"),
            one: traced::Mutex::new("input.wgi.one", None),
            nav_one: traced::Mutex::new("input.wgi.nav_one", None),
            multi_gamepads: traced::Mutex::new("input.wgi.multi_gamepads", (0, Vec::new(), None)),
            multi_gamepad_cache: MultiGamepadCache::new(),
            stamps: traced::Mutex::new("input.wgi.stamps", Vec::new()),
            stamp_cache: StampCache::new(),
            axes: traced::Mutex::new("input.wgi.axes", Vec::new()),
            rest: traced::Mutex::new("input.wgi.rest", Vec::new()),
            rest_gen: AtomicU64::new(1),
            raw_meta: RawMetaCache::new(),
        }
    }

    fn clear_cached(&self, reset_multi_epoch: bool) {
        for l in [&self.gamepads, &self.navs, &self.raws] {
            l.forget();
        }
        *super::super::lock_state(&self.one, "wgi::one") = None;
        *super::super::lock_state(&self.nav_one, "wgi::nav_one") = None;
        {
            let mut g = super::super::lock_state(&self.multi_gamepads, "wgi::multi_gamepads");
            if reset_multi_epoch {
                g.0 = 0;
            }
            g.1.clear();
            g.2 = None;
            self.multi_gamepad_cache.clear();
        }
        {
            super::super::lock_state(&self.stamps, "wgi::stamps").clear();
            self.stamp_cache.clear();
        }
        super::super::lock_state(&self.axes, "wgi::axes").clear();
        self.rest.lock().clear();
        self.rest_gen.fetch_add(1, Ordering::Release);
        // SAFETY: Cached `IWeakReference` pointers are live and owned by `raw_meta`.
        self.raw_meta.clear(|p| unsafe { release(p) });
        self.counters.tried.store(0, Ordering::Relaxed);
    }

    /// Resets all mutable runtime/session state for test isolation.
    /// Process-lifetime installed detours (`detours`, `counters.enabled`, `counters.busy`)
    /// are intentionally left intact.
    #[cfg(test)]
    pub(super) fn reset(&self) {
        self.clear_cached(true);
        self.counters.reads.store(0, Ordering::Relaxed);
        self.counters.poll.reset_session();
    }
}

pub(super) static STATE: WgiState = WgiState::new();

pub fn take_reads() -> u32 {
    STATE.counters.reads.swap(0, Ordering::Relaxed)
}

/// Whether the gamepad and raw controller reads are both hooked (the others come along
/// when there's such a controller).
pub(super) fn both() -> bool {
    STATE.counters.enabled.load(Ordering::Relaxed) & (GAMEPAD_BIT | RAW_BIT)
        == GAMEPAD_BIT | RAW_BIT
}

pub fn hidden() {
    super::super::lock_state(&STATE.axes, "wgi::axes").clear();
}

/// Controllers changed: the copy's own controllers are learnt again, and what has no
/// controller to hook through yet is tried again (`input::devices_changed`).
pub fn devices_changed() {
    STATE.clear_cached(false);
    STATE.counters.poll.mark_devices_changed();
}

/// Port `port`'s controller as a gamepad reads it now: a real XInput pad read in this
/// process (not the session's copy of it, a tick or two behind), else the session's; a
/// HID pad the game reads natively isn't echoed here too.
pub(super) fn own_pad_at(snap: &InputSnapshot, port: usize) -> VirtualPad {
    super::super::own_pad_at(snap, port)
        .filter(|p| p.xinput_slot.is_some() || !super::super::own_hid_read(p.hid_key))
        .unwrap_or_default()
}

pub(super) fn own_pad(snap: &InputSnapshot) -> VirtualPad {
    own_pad_at(snap, 0)
}

pub(super) fn assign_multi_gamepad_in(
    g: &mut (u64, Vec<MultiGamepadEntry>, Option<std::time::Instant>),
    stamp: u64,
    this: usize,
    port_count: usize,
    now: std::time::Instant,
) -> Option<usize> {
    if g.0 != stamp {
        g.0 = stamp;
        g.1.clear();
        g.2 = None;
    }
    if !g.2.is_none_or(|t| now < t) {
        let mut earliest: Option<std::time::Instant> = None;
        g.1.retain(|(_, _, t)| {
            if now.saturating_duration_since(*t) < MULTI_GAMEPAD_TTL {
                let exp = *t + MULTI_GAMEPAD_TTL;
                earliest = Some(match earliest {
                    Some(prev) => prev.min(exp),
                    None => exp,
                });
                true
            } else {
                false
            }
        });
        g.2 = earliest;
    }
    if let Some((_, port, t)) = g.1.iter_mut().find(|(p, _, _)| *p == this) {
        let port = *port;
        let old_exp = *t + MULTI_GAMEPAD_TTL;
        *t = now;
        let new_exp = now + MULTI_GAMEPAD_TTL;
        if g.2 == Some(old_exp) {
            g.2 = g.1.iter().map(|(_, _, ts)| *ts + MULTI_GAMEPAD_TTL).min();
        } else {
            g.2 = Some(match g.2 {
                Some(prev) => prev.min(new_exp),
                None => new_exp,
            });
        }
        return (port < port_count).then_some(port);
    }
    if let Some(free) = (0..port_count).find(|port| !g.1.iter().any(|(_, used, _)| used == port)) {
        let exp = now + MULTI_GAMEPAD_TTL;
        g.1.push((this, free, now));
        g.2 = Some(match g.2 {
            Some(prev) => prev.min(exp),
            None => exp,
        });
        return Some(free);
    }
    None
}

pub(super) fn assign_multi_gamepad(this: usize, port_count: usize) -> Option<usize> {
    let stamp = super::super::seat_stamp();
    let now_ms = coarse_ms();
    if let Some(port) = STATE
        .multi_gamepad_cache
        .read(stamp, this, port_count, now_ms)
    {
        return Some(port);
    }
    let now = std::time::Instant::now();
    let mut g = super::super::lock_state(&STATE.multi_gamepads, "wgi::multi_gamepads");
    let port = assign_multi_gamepad_in(&mut g, stamp, this, port_count, now);
    if let Some(p) = port {
        STATE
            .multi_gamepad_cache
            .write(stamp, this, port_count, p, now_ms);
    }
    port
}

/// The timestamp for gamepad `this`'s reading of `pad`: a new one whenever what it says
/// changed, else the last one. The real timestamp is the real pad's, which moves only
/// when that pad does; a game that skips readings whose timestamp didn't move kept the
/// copy's stick where it was until the pad underneath moved, which could be another
/// player's.
pub(super) fn stamp(this: usize, pad: &VirtualPad, real_ts: u64) -> u64 {
    let (lo, hi) = pack_stamp_pad(pad);
    if let Some(ts) = STATE.stamp_cache.read(this, lo, hi) {
        return ts;
    }
    let mut stamps = super::super::lock_state(&STATE.stamps, "wgi::stamps");
    let same = |a: &VirtualPad, b: &VirtualPad| {
        (
            a.connected,
            a.buttons,
            a.left_trigger,
            a.right_trigger,
            a.thumb_lx,
            a.thumb_ly,
            a.thumb_rx,
            a.thumb_ry,
        ) == (
            b.connected,
            b.buttons,
            b.left_trigger,
            b.right_trigger,
            b.thumb_lx,
            b.thumb_ly,
            b.thumb_rx,
            b.thumb_ry,
        )
    };
    let ts = match stamps.iter_mut().find(|(p, _, _)| *p == this) {
        Some((_, last, ts)) => {
            if !same(last, pad) {
                *ts = real_ts.max(ts.saturating_add(1));
                *last = *pad;
            }
            *ts
        }
        None => {
            if stamps.len() >= 16 {
                stamps.remove(0);
            }
            stamps.push((this, *pad, real_ts));
            real_ts
        }
    };
    STATE.stamp_cache.write(this, lo, hi, ts);
    ts
}

/// Whether controller `this` in `slot` is the one standing in for the copy's controller:
/// Windows lists every pad connected to the PC, and each answering with it would be a
/// second controller. The first one read takes it, and another once it hasn't been read
/// for two seconds (the game let it go).
fn stand_in(
    slot: &traced::Mutex<Option<(usize, std::time::Instant)>>,
    this: usize,
    now: std::time::Instant,
) -> bool {
    let mut one = super::super::lock_state(slot, "wgi::stand_in");
    match *one {
        Some((p, _)) if p == this => {}
        Some((_, t)) if now.duration_since(t) < std::time::Duration::from_secs(2) => return false,
        _ => {}
    }
    *one = Some((this, now));
    true
}

pub(super) fn the_one(this: usize, now: std::time::Instant) -> bool {
    stand_in(&STATE.one, this, now)
}

/// The UI navigation controller standing in for the copy's until its own is learnt.
pub(super) fn nav_one(this: usize, now: std::time::Instant) -> bool {
    stand_in(&STATE.nav_one, this, now)
}
