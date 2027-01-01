use super::*;
use peerparty_protocol::session::InstanceSpec;
use std::sync::OnceLock;

type XInputCallbacks = (fn(), fn());
static XINPUT_CALLBACKS: OnceLock<XInputCallbacks> = OnceLock::new();

pub(super) fn register_xinput_callbacks(stop_rumble: fn(), reset_fallback: fn()) {
    let _ = XINPUT_CALLBACKS.set((stop_rumble, reset_fallback));
}

fn call_stop_all_rumble() {
    if let Some(&(stop, _)) = XINPUT_CALLBACKS.get() {
        stop();
    }
}

fn call_reset_xinput_shm_fallback() {
    if let Some(&(_, reset)) = XINPUT_CALLBACKS.get() {
        reset();
    } else {
        GLOBALS.xinput.reset_shm_fallback();
    }
}

/// How long a split-screen copy waits for its input block before seeing the real
/// controllers.
pub(super) const BLOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(15);

/// The split-screen copy's seat state as `Virtual` last reported it.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SeatStatus {
    Unknown = 0,
    NoController = 1,
    Controller = 2,
}

impl SeatStatus {
    fn from_u32(v: u32) -> SeatStatus {
        match v {
            1 => SeatStatus::NoController,
            2 => SeatStatus::Controller,
            _ => SeatStatus::Unknown,
        }
    }
}

/// Consolidated split-screen seat identity and opening claim-press replay state.
///
/// # Lock ordering
/// `pads` and `steam_handles_seen` are independent leaf mutexes; never hold both at the
/// same time, and never hold either across logging or SHM reads. All other fields are
/// lock-free atomics or `OnceLock` caches.
pub(super) struct SeatState {
    /// The split-screen copy's seat status as `Virtual` last reported it.
    pub(super) seen: AtomicU32,
    /// Primary controller's `xinput_slot + 1` (0 for none).
    pub(super) slot: AtomicU32,
    /// Primary controller's `hid_key`.
    pub(super) key: AtomicU64,
    /// Topology flags (`INPUT_FLAG_PAD_STANDBY`) remembered for `BlockAll`.
    pub(super) flags: AtomicU32,
    /// Pinned keyboard `device_key` remembered for `BlockAll` topology.
    pub(super) kb_device_key: AtomicU64,
    /// Pinned mouse `device_key` remembered for `BlockAll` topology.
    pub(super) mouse_device_key: AtomicU64,
    /// Full multi-pad seat identity (`0..=8` pads, at rest) remembered for `BlockAll` topology.
    pub(super) pads: Mutex<
        Option<(
            [VirtualPad; peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE],
            u8,
        )>,
    >,
    /// Monotonic hash of all connected ports' identities (for `seat_stamp()`).
    pub(super) multi_hash: AtomicU64,
    /// When the seat got the controller it has now (`since_start_ms`; 0 never).
    pub(super) at_ms: AtomicU64,
    /// Whether the previous SHM snapshot held the seat's controller via `INPUT_FLAG_PAD_HELD`.
    pub(super) shm_pad_held: AtomicBool,
    /// Buttons (`XINPUT_GAMEPAD`'s) of the press that took the seat, until replayed; 0 for none.
    pub(super) opening: AtomicU32,
    /// When the game first read the opening press (`since_start_ms`; 0 not yet).
    pub(super) opening_first_ms: AtomicU64,
    /// How many times the game has read the opening press.
    pub(super) opening_reads: AtomicU32,
    /// Cached `own_session_index()`.
    session_index: OnceLock<usize>,
    /// Recently logged `(steam_input_handle, is_own)` pairs for change-only logging.
    steam_handles_seen: Mutex<Vec<(u64, bool)>>,
    /// Monotonic origin for `since_start_ms()`.
    start: OnceLock<std::time::Instant>,
}

impl SeatState {
    pub(super) const fn new() -> Self {
        Self {
            seen: AtomicU32::new(SeatStatus::Unknown as u32),
            slot: AtomicU32::new(0),
            key: AtomicU64::new(0),
            flags: AtomicU32::new(0),
            kb_device_key: AtomicU64::new(0),
            mouse_device_key: AtomicU64::new(0),
            pads: Mutex::new("input.seat.pads", None),
            multi_hash: AtomicU64::new(0),
            at_ms: AtomicU64::new(0),
            shm_pad_held: AtomicBool::new(false),
            opening: AtomicU32::new(0),
            opening_first_ms: AtomicU64::new(0),
            opening_reads: AtomicU32::new(0),
            session_index: OnceLock::new(),
            steam_handles_seen: Mutex::new("input.seat.steam_handles_seen", Vec::new()),
            start: OnceLock::new(),
        }
    }

    pub(super) fn reset_transient(&self) {
        self.shm_pad_held.store(false, Ordering::Relaxed);
        self.opening.store(0, Ordering::Release);
        self.opening_first_ms.store(0, Ordering::Relaxed);
        self.opening_reads.store(0, Ordering::Relaxed);
    }
}

pub(super) static SEAT: SeatState = SeatState::new();

pub(super) fn seat_status() -> SeatStatus {
    SeatStatus::from_u32(SEAT.seen.load(Ordering::Relaxed))
}

pub(super) fn set_seat_status(status: SeatStatus) {
    SEAT.seen.store(status as u32, Ordering::Relaxed);
}

fn virtual_policy_stamp(
    base: usize,
    hseq: u32,
    pseq: u32,
    snap: &InputSnapshot,
) -> (usize, u32, u32, u32, u32, u64, u64) {
    (
        base,
        hseq,
        pseq,
        snap.seq,
        snap.flags,
        snap.keyboard.device_key,
        snap.mouse.device_key,
    )
}

pub(super) fn virtual_policy(snap: InputSnapshot) -> Policy {
    thread_local! {
        static LAST_STAMP: std::cell::Cell<(usize, u32, u32, u32, u32, u64, u64)> =
            const { std::cell::Cell::new((0, u32::MAX, u32::MAX, 0, 0, 0, 0)) };
    }
    let (base, hseq, pseq) = shm::snap_stamp();
    let stamp = virtual_policy_stamp(base, hseq, pseq, &snap);
    let unchanged = base != 0
        && LAST_STAMP.try_with(|c| c.get() == stamp).unwrap_or(false)
        && seat_status() != SeatStatus::Unknown;
    if !unchanged {
        note_seat_snap(&snap, snap.flags);
        if base != 0 {
            let _ = LAST_STAMP.try_with(|c| c.set(stamp));
        }
    }
    if snap.flags & INPUT_FLAG_PAD_HELD != 0 {
        SEAT.shm_pad_held.store(true, Ordering::Relaxed);
        call_stop_all_rumble();
        Policy::BlockAll
    } else {
        if SEAT.shm_pad_held.load(Ordering::Relaxed)
            && SEAT.shm_pad_held.swap(false, Ordering::Relaxed)
        {
            cursor::reset_anchor_base();
            if STATE.installed.load(Ordering::Relaxed) {
                dinput::hidden();
                wgi::hidden();
                gameinput::hidden();
                hid::hidden();
            }
        }
        Policy::Virtual(snap)
    }
}

/// Refreshes the cached seat (`SEAT_SEEN`/`SEAT.slot`/`SEAT.key`/`SEAT.pads`) from SHM when attached
/// and in `Virtual` mode. Called while `pads_held_back()` is true and at the start of
/// `devices_changed` so `topology()` never serves a stale pre-overlay seat during a
/// `WM_DEVICECHANGE` rescan.
pub(super) fn sync_seat_from_shm(held: bool) {
    if shm::attached()
        && let Some(snap) = shm::read()
        && snap.mode == InputMode::Virtual
    {
        let flags = if held {
            snap.flags | INPUT_FLAG_PAD_HELD
        } else {
            snap.flags
        };
        note_seat_snap(&snap, flags);
    }
}

pub(super) fn note_seat_snap(snap: &InputSnapshot, flags: u32) {
    SEAT.flags
        .store(flags & INPUT_FLAG_PAD_STANDBY, Ordering::Relaxed);
    SEAT.kb_device_key
        .store(snap.keyboard.device_key, Ordering::Relaxed);
    SEAT.mouse_device_key
        .store(snap.mouse.device_key, Ordering::Relaxed);
    let count = snap.effective_pad_count();
    let mut hash = 0x517c_c1b7_2722_0a95u64 ^ (count as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    for i in 0..count {
        if let Some(p) = snap.pad_at(i) {
            let slot_bits = p.xinput_slot.map_or(0xffu64, u64::from);
            let non_xi_bits = p.non_xinput_slot.map_or(0xffu64, u64::from);
            let mix = p.hid_key
                ^ p.wgi_id.rotate_left(13)
                ^ (non_xi_bits << 48)
                ^ (slot_bits << 56)
                ^ (u64::from(p.connected) << 63);
            hash = hash.rotate_left(7) ^ mix.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        }
    }
    let hash = if hash == 0 { 1 } else { hash };
    if SEAT.multi_hash.load(Ordering::Acquire) != hash {
        let mut pads = super::lock_state(&SEAT.pads, "seat::pads");
        if SEAT.multi_hash.load(Ordering::Relaxed) != hash {
            let mut resting =
                [VirtualPad::default(); peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE];
            for (i, slot) in resting.iter_mut().enumerate().take(count) {
                if let Some(p) = snap.pad_at(i) {
                    *slot = VirtualPad {
                        connected: p.connected,
                        xinput_slot: p.xinput_slot,
                        non_xinput_slot: p.non_xinput_slot,
                        hid_key: p.hid_key,
                        wgi_id: p.wgi_id,
                        ..Default::default()
                    };
                }
            }
            *pads = Some((resting, count as u8));
            SEAT.multi_hash.store(hash, Ordering::Release);
            drop(pads);
            call_reset_xinput_shm_fallback();
        }
    }
    note_seat(&snap.pad, flags, snap.any_pad_connected());
}

pub(super) fn note_seat(pad: &VirtualPad, flags: u32, any_connected: bool) {
    let slot = pad.xinput_slot.map_or(0, |k| u32::from(k) + 1);
    let moved = SEAT.slot.load(Ordering::Relaxed) != slot;
    if moved {
        SEAT.slot.store(slot, Ordering::Relaxed);
    }
    if moved
        || SEAT.key.load(Ordering::Relaxed) != pad.hid_key
        || (any_connected && seat_status() != SeatStatus::Controller)
    {
        SEAT.key.store(pad.hid_key, Ordering::Relaxed);
        SEAT.at_ms.store(since_start_ms(), Ordering::Relaxed);
        reset_xinput_shm_fallback();
        // Only a genuine in-game first-use claim press replays on the game's first
        // reads; overlay swaps, pre-seating, and HID correlation updates never replay.
        let opening = if pad.connected
            && (flags & INPUT_FLAG_CLAIM_PRESS != 0)
            && (flags & INPUT_FLAG_PAD_HELD == 0)
        {
            pad.buttons & 0xFFFF
        } else {
            0
        };
        SEAT.opening_first_ms.store(0, Ordering::Relaxed);
        SEAT.opening_reads.store(0, Ordering::Relaxed);
        SEAT.opening.store(opening, Ordering::Release);
    }
    let seen = if any_connected {
        SeatStatus::Controller
    } else {
        SeatStatus::NoController
    };
    if seat_status() != seen {
        set_seat_status(seen);
        reset_xinput_shm_fallback();
    }
}

/// How long after the seat is taken the press is still given to a game that hasn't read
/// the controller yet.
pub(super) const OPENING_WITHIN_MS: u64 = 2000;
/// How long, and for how many reads at least, the game reads the press down: a few
/// frames, as a quick tap lasts.
pub(super) const OPENING_HOLD_MS: u64 = 80;
pub(super) const OPENING_HOLD_READS: u32 = 3;

/// The press that took the seat, given to the game in its first reads of its new
/// controller. A game polls a controller that isn't there now and then only (some input
/// libraries check an absent slot every few hundred ms): it first read its new one after
/// the press that took the seat was over, and that press never reached it. Its buttons
/// are held down in `out` (an `XINPUT_STATE`) for a few frames from the game's first
/// read, with the packet number moved so a game that skips unchanged packets sees both
/// the press and its release.
pub(super) fn replay_opening(out: *mut u8) {
    let buttons = SEAT.opening.load(Ordering::Acquire);
    if buttons == 0 || out.is_null() {
        return;
    }
    let now = since_start_ms();
    let at = SEAT.at_ms.load(Ordering::Relaxed);
    if now.saturating_sub(at) > OPENING_WITHIN_MS
        && SEAT.opening_first_ms.load(Ordering::Relaxed) == 0
    {
        SEAT.opening.store(0, Ordering::Relaxed);
        log!(
            "input: the press that took this copy's seat ({buttons:#06x}) wasn't given to the game: it didn't read its controller within {} s",
            OPENING_WITHIN_MS / 1000
        );
        return;
    }
    let first = match SEAT.opening_first_ms.compare_exchange(
        0,
        now,
        Ordering::Relaxed,
        Ordering::Relaxed,
    ) {
        Ok(_) => {
            log!(
                "input: the game first read its new controller {} ms after the press that took the seat ({buttons:#06x}): that press is given to it now, held for {OPENING_HOLD_MS} ms",
                now.saturating_sub(at)
            );
            now
        }
        Err(f) => f,
    };
    // XINPUT_STATE: dwPacketNumber, then XINPUT_GAMEPAD (wButtons first).
    // SAFETY: Caller passed a valid writable `XINPUT_STATE` buffer of at least 6 bytes (`out`).
    unsafe {
        let packet = std::ptr::read_unaligned(out as *const u32);
        std::ptr::write_unaligned(out as *mut u32, packet ^ 0x8000_0000);
        let w = std::ptr::read_unaligned(out.add(4) as *const u16);
        std::ptr::write_unaligned(out.add(4) as *mut u16, w | buttons as u16);
    }
    let reads = SEAT.opening_reads.fetch_add(1, Ordering::Relaxed) + 1;
    if reads >= OPENING_HOLD_READS && now.saturating_sub(first) >= OPENING_HOLD_MS {
        SEAT.opening.store(0, Ordering::Relaxed);
    }
}

/// A split-screen copy's seat while the overlay has the controllers (`BlockAll`): its
/// last `Virtual` snapshot's controller, at rest. The overlay changes what the game
/// reads, never which controllers it sees: shown all of them meanwhile, a game opened
/// another player's DualSense, took it as its own and stopped reading its player's Xbox
/// pad, then lost it when the overlay closed and was left with no controller.
pub(super) fn seat() -> Option<InputSnapshot> {
    #[cfg(test)]
    if test_policy().lock().is_some() {
        return None;
    }
    let seen = seat_status();
    if seen == SeatStatus::Unknown || !shm::attached() {
        return None;
    }
    let flags = SEAT.flags.load(Ordering::Relaxed);
    let keyboard = peerparty_protocol::input_shm::VirtualKeyboard {
        device_key: SEAT.kb_device_key.load(Ordering::Relaxed),
        ..Default::default()
    };
    let mouse = peerparty_protocol::input_shm::VirtualMouse {
        device_key: SEAT.mouse_device_key.load(Ordering::Relaxed),
        ..Default::default()
    };
    if let Some((pads, count)) = *super::lock_state(&SEAT.pads, "seat::pads") {
        let pad = if count > 0 {
            pads[0]
        } else {
            VirtualPad::default()
        };
        return Some(InputSnapshot {
            mode: InputMode::Virtual,
            flags,
            pad,
            pads,
            pad_count: count,
            keyboard,
            mouse,
            ..Default::default()
        });
    }
    let slot = SEAT.slot.load(Ordering::Relaxed);
    let pad = VirtualPad {
        connected: seen == SeatStatus::Controller,
        xinput_slot: slot.checked_sub(1).and_then(|k| u8::try_from(k).ok()),
        hid_key: SEAT.key.load(Ordering::Relaxed),
        ..Default::default()
    };
    Some(InputSnapshot {
        mode: InputMode::Virtual,
        flags,
        pad,
        keyboard,
        mouse,
        ..Default::default()
    })
}

/// `seat()`, or for a split-screen copy that has never been told one (the overlay had
/// the controllers from the start, or the copy plays with none) a seat with no
/// controller: it owns none of them. Taken as no seat at all, every other player's
/// controller, its rumble and its sound device reached the copy.
pub(super) fn seat_or_nothing() -> Option<InputSnapshot> {
    seat().or_else(|| {
        (shm::attached() || crate::window::in_pane()).then(|| {
            // Preserve `INPUT_FLAG_PAD_STANDBY` from a `BlockAll` SHM header so a copy
            // starting while the launching shell or overlay is open still exposes a
            // single cloaked standby anchor (at rest) during startup HID/DirectInput/WGI
            // enumeration instead of hiding every controller permanently.
            let flags = shm::read().map_or(0, |s| s.flags & INPUT_FLAG_PAD_STANDBY);
            if flags & INPUT_FLAG_PAD_STANDBY == 0 {
                crate::log_throttled!(1, |_| {
                    log!("input: the controllers are held before this copy has a seat: it owns none of them until it has one");
                });
            }
            InputSnapshot { mode: InputMode::Virtual, flags, ..Default::default() }
        })
    })
}

/// Which controllers the game sees: `policy()`, but a split-screen copy's seat while
/// the overlay has the controllers (`seat_or_nothing`), at rest.
pub(super) fn topology() -> Policy {
    match pad_policy() {
        Policy::BlockAll => seat_or_nothing().map_or(Policy::BlockAll, Policy::Virtual),
        p => p,
    }
}

/// A value that changes whenever the copy's seat does (another controller, or its slot):
/// what was chosen for one seat is chosen again for the next.
pub(super) fn seat_stamp() -> u64 {
    SEAT.at_ms.load(Ordering::Relaxed)
        ^ SEAT.key.load(Ordering::Relaxed).rotate_left(17)
        ^ (u64::from(SEAT.slot.load(Ordering::Relaxed)) << 56)
        ^ SEAT.multi_hash.load(Ordering::Relaxed)
}

/// This copy's index in its session, where its controllers start in Steam Input's list.
fn own_session_index() -> usize {
    *SEAT.session_index.get_or_init(|| {
        session_index_from(
            InstanceSpec::from_env().as_ref(),
            std::env::var(peerparty_protocol::env::PLAYER_SLOT)
                .ok()
                .as_deref(),
        )
    })
}

/// The index in `PEERPARTY_INSTANCE`, else `PEERPARTY_PLAYER_SLOT` (0 if unset). They
/// differ for a copy alone that plays as a later player: its controllers are the first.
fn session_index_from(spec: Option<&InstanceSpec>, player_slot: Option<&str>) -> usize {
    spec.map(|s| s.id.0 as usize)
        .or_else(|| player_slot.and_then(|s| s.trim().parse().ok()))
        .unwrap_or(0)
}

fn steam_input_owns_handle<'a>(
    snap: &InputSnapshot,
    handle: u64,
    idx: Option<i32>,
    base: usize,
    xinput_index: impl Fn(u64) -> Option<i32>,
    all_handles: impl FnOnce() -> std::borrow::Cow<'a, [u64]>,
) -> bool {
    if !snap.any_pad_connected() {
        return false;
    }
    match idx {
        Some(gi @ 0..=3) if snap.port_for_xinput(gi as u8).is_some() => true,
        // Steam Input explicitly reported an XInput slot that does not match any
        // `xinput_slot` in `snap`: never fall back to list position against a
        // non-XInput pad or another player's XInput pad.
        Some(0..) => false,
        _ => {
            let list = all_handles();
            let mut non_xinput: Option<Vec<u64>> = None;
            (0..snap.effective_pad_count()).any(|i| {
                snap.pad_at(i).filter(|p| p.connected).is_some_and(|p| {
                    if let Some(slot) = p.xinput_slot {
                        // Native action mode where Steam Input returned `-1`/`None` for
                        // an XInput pad: match its slot index in the full handle list.
                        list.get(usize::from(slot)) == Some(&handle)
                    } else {
                        // Non-XInput pad: filter out XInput handles so an idle or other
                        // player's XInput pad never shifts the index, and prefer the
                        // session-wide `non_xinput_slot` ordinal when populated.
                        let filtered = non_xinput.get_or_insert_with(|| {
                            list.iter()
                                .copied()
                                .filter(|&h| {
                                    if h == handle {
                                        idx.is_none_or(|gi| gi < 0)
                                    } else {
                                        xinput_index(h).is_none_or(|gi| gi < 0)
                                    }
                                })
                                .collect()
                        });
                        let target = p.non_xinput_slot.map(usize::from).unwrap_or(base + i);
                        filtered.get(target) == Some(&handle)
                    }
                })
            })
        }
    }
}

/// Whether Steam Input's actions read for controller `handle` are held at rest:
/// everything while the overlay has the controllers; in a split-screen copy, every
/// controller but its own. Steam Input numbers its controllers itself; `xinput_index`
/// asks it which XInput slot one is (`GetGamepadIndexForController`), which places the
/// copy's XInput controller. When Steam Input is in native action mode (`-1`), `all_handles`
/// maps the copy to its slot's handle in the connected list so controllers aren't all
/// deadlocked; non-XInput pads index the XInput-filtered handle list using
/// `non_xinput_slot` (falling back to `base + port`).
pub fn steam_input_held(
    handle: u64,
    xinput_index: impl Fn(u64) -> Option<i32>,
    all_handles: impl FnOnce() -> Vec<u64>,
) -> bool {
    match policy() {
        Policy::PassThrough => false,
        Policy::BlockAll => true,
        Policy::Virtual(snap) => {
            first_use(
                &GLOBALS.api_usage.steam_input,
                "Steam Input actions (its own controllers only)",
            );
            let own = if snap.any_pad_connected() {
                steam_input_owns_handle(
                    &snap,
                    handle,
                    xinput_index(handle),
                    own_session_index(),
                    &xinput_index,
                    || std::borrow::Cow::Owned(all_handles()),
                )
            } else {
                false
            };
            note_steam_handle(handle, own);
            !own
        }
    }
}

/// Whether Steam Input controller `handle` should remain visible in
/// `GetConnectedControllers` for this copy (uses `topology()` so opening the overlay
/// doesn't make the controller look unplugged).
pub fn steam_input_visible(
    handle: u64,
    xinput_index: impl Fn(u64) -> Option<i32>,
    all_handles: &[u64],
) -> bool {
    match topology() {
        Policy::PassThrough | Policy::BlockAll => true,
        Policy::Virtual(snap) => {
            if !snap.any_pad_connected() {
                return false;
            }
            steam_input_owns_handle(
                &snap,
                handle,
                xinput_index(handle),
                own_session_index(),
                &xinput_index,
                || std::borrow::Cow::Borrowed(all_handles),
            )
        }
    }
}

/// Into the log when a Steam Input controller starts or stops being the copy's own.
pub(super) fn note_steam_handle(handle: u64, own: bool) {
    let mut seen = super::lock_state(&SEAT.steam_handles_seen, "seat::steam_handles_seen");
    match seen.iter_mut().find(|(h, _)| *h == handle) {
        Some((_, was)) if *was == own => return,
        Some((_, was)) => *was = own,
        None => {
            if seen.len() >= 16 {
                seen.remove(0);
            }
            seen.push((handle, own));
        }
    }
    drop(seen);
    log!(
        "input: Steam Input controller {handle:#x} is {}",
        if own {
            "this copy's own: its actions read as they are"
        } else {
            "another player's: its actions read at rest"
        }
    );
}

/// How long a copy whose game opens HID controllers itself (`device::game_opens_pads`)
/// is shown no XInput pad for its new HID controller, waiting for the game to open it:
/// shown the virtual one meanwhile, a game took the DualSense player for an Xbox one and
/// showed Xbox buttons. One that doesn't open it gets the virtual pad after this.
pub(super) const NATIVE_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// How long the seat has had the controller it has now (`note_seat`).
pub(super) fn seat_age() -> Option<std::time::Duration> {
    let at = SEAT.at_ms.load(Ordering::Relaxed);
    (at != 0).then(|| std::time::Duration::from_millis(since_start_ms().saturating_sub(at)))
}

pub(super) fn since_start_ms() -> u64 {
    // 1 at the start, so 0 stays "never".
    SEAT.start
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis() as u64
        + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn note_seat_snap_updates_pads_and_hash_atomically() {
        let _turn = crate::overlay::test_turn();
        let pad1 = VirtualPad {
            connected: true,
            hid_key: 0x1111,
            ..Default::default()
        };
        let mut snap1 = InputSnapshot {
            pad: pad1,
            pad_count: 1,
            ..Default::default()
        };
        snap1.pads[0] = pad1;
        note_seat_snap(&snap1, 0);
        let h1 = SEAT.multi_hash.load(Ordering::Acquire);
        {
            let guard = super::super::lock_state(&SEAT.pads, "seat::pads");
            let (pads, count) = guard.expect("pads populated");
            assert_eq!(count, 1);
            assert_eq!(pads[0].hid_key, 0x1111);
        }

        let pad2a = VirtualPad {
            connected: true,
            hid_key: 0x2222,
            ..Default::default()
        };
        let pad2b = VirtualPad {
            connected: true,
            hid_key: 0x3333,
            wgi_id: 0x4444,
            ..Default::default()
        };
        let mut snap2 = InputSnapshot {
            pad: pad2a,
            pad_count: 2,
            ..Default::default()
        };
        snap2.pads[0] = pad2a;
        snap2.pads[1] = pad2b;
        note_seat_snap(&snap2, 0);
        let h2 = SEAT.multi_hash.load(Ordering::Acquire);
        assert_ne!(h1, h2);
        {
            let guard = super::super::lock_state(&SEAT.pads, "seat::pads");
            let (pads, count) = guard.expect("pads updated");
            assert_eq!(count, 2);
            assert_eq!(pads[0].hid_key, 0x2222);
            assert_eq!(pads[1].hid_key, 0x3333);
            assert_eq!(pads[1].wgi_id, 0x4444);
        }
    }

    #[test]
    fn virtual_policy_stamp_changes_when_kbm_device_keys_change() {
        let mut snap_a = InputSnapshot {
            seq: 7,
            flags: 0,
            ..Default::default()
        };
        snap_a.keyboard.device_key = 0xAAAA;
        snap_a.mouse.device_key = 0xBBBB;

        let mut snap_kb = snap_a;
        snap_kb.keyboard.device_key = 0xCCCC;

        let mut snap_mouse = snap_a;
        snap_mouse.mouse.device_key = 0xDDDD;

        let s0 = virtual_policy_stamp(0x1000, 1, 2, &snap_a);
        assert_ne!(s0, virtual_policy_stamp(0x1000, 1, 2, &snap_kb));
        assert_ne!(s0, virtual_policy_stamp(0x1000, 1, 2, &snap_mouse));
    }

    #[test]
    fn note_seat_snap_populates_pads_even_for_zero_pad_snapshot() {
        let _turn = crate::overlay::test_turn();
        *super::super::lock_state(&SEAT.pads, "seat::pads") = None;
        SEAT.multi_hash.store(0, Ordering::Release);

        let empty = InputSnapshot::default();
        note_seat_snap(&empty, 0);

        assert_ne!(SEAT.multi_hash.load(Ordering::Acquire), 0);
        let guard = super::super::lock_state(&SEAT.pads, "seat::pads");
        let (_, count) = guard.expect("zero-pad snapshot should still initialize SEAT.pads");
        assert_eq!(count, 0);
    }

    #[test]
    fn steam_input_mixed_pads_does_not_leak_other_players_xinput_handle() {
        let pad_xinput = VirtualPad {
            connected: true,
            xinput_slot: Some(0),
            ..Default::default()
        };
        let pad_hid = VirtualPad {
            connected: true,
            xinput_slot: None,
            hid_key: 0xABCD,
            ..Default::default()
        };
        let mut snap = InputSnapshot {
            pad: pad_xinput,
            pad_count: 2,
            ..Default::default()
        };
        snap.pads[0] = pad_xinput;
        snap.pads[1] = pad_hid;

        // `0x2222` is another player's XInput controller (slot 1), listed at index 0 in
        // `GetConnectedControllers`. Even though `snap` also owns a non-XInput pad (port 1),
        // `0x2222` must not falsely match port 0's `xinput_slot == Some(0)` via `list[0]`.
        let list = [0x2222u64, 0x3333u64];
        assert!(!steam_input_owns_handle(
            &snap,
            0x2222,
            Some(1),
            0,
            |_| None,
            || std::borrow::Cow::Borrowed(&list),
        ));
        // Own XInput slot 0 matches directly via `port_for_xinput`.
        assert!(steam_input_owns_handle(
            &snap,
            0x1111,
            Some(0),
            0,
            |_| None,
            || std::borrow::Cow::Borrowed(&list),
        ));
        // Own non-XInput pad at port 1 still matches `list[base + 1]` when `non_xinput_slot` is absent.
        assert!(steam_input_owns_handle(
            &snap,
            0x3333,
            None,
            0,
            |_| None,
            || std::borrow::Cow::Borrowed(&list),
        ));
    }

    #[test]
    fn steam_input_copy_alone_as_a_later_player_keeps_its_hid_pad() {
        use peerparty_protocol::session::InstanceId;

        let pad = VirtualPad {
            connected: true,
            xinput_slot: None,
            hid_key: 0xABCD,
            ..Default::default()
        };
        let snap = InputSnapshot {
            mode: InputMode::Virtual,
            pad,
            ..Default::default()
        };
        let list = [0x1111u64];
        let spec = InstanceSpec::solo(InstanceId(0), 2);
        let base = session_index_from(Some(&spec), Some("2"));
        // What both `steam_input_held` and `steam_input_visible` decide on.
        assert!(steam_input_owns_handle(
            &snap,
            0x1111,
            Some(-1),
            base,
            |_| Some(-1),
            || std::borrow::Cow::Borrowed(&list),
        ));

        // A copy of several has the same index either way; without a spec it's the slot.
        let spec = InstanceSpec::solo(InstanceId(1), 1);
        assert_eq!(session_index_from(Some(&spec), Some("1")), 1);
        assert_eq!(session_index_from(None, Some("1")), 1);
        assert_eq!(session_index_from(None, None), 0);
    }

    #[test]
    fn steam_input_solo_idle_xbox_plus_non_xinput_owns_only_non_xinput() {
        let (xbox, ds) = (0xAA00u64, 0xBB00u64);
        let list = [xbox, ds];
        let gi = |h: u64| match h {
            h if h == xbox => Some(0),
            h if h == ds => Some(-1),
            _ => None,
        };
        let ds_pad = VirtualPad {
            connected: true,
            non_xinput_slot: Some(0),
            hid_key: 0x054c_0ce6,
            ..Default::default()
        };
        let snap = InputSnapshot {
            mode: InputMode::Virtual,
            ..Default::default()
        }
        .with_pads(&[ds_pad]);
        let owns =
            |h: u64| steam_input_owns_handle(&snap, h, gi(h), 0, gi, || list.as_slice().into());
        assert!(owns(ds));
        assert!(!owns(xbox));
    }

    #[test]
    fn steam_input_solo_non_xinput_port0_plus_xbox_port1_owns_both() {
        let (xbox, ds) = (0xAA00u64, 0xBB00u64);
        let list = [xbox, ds];
        let gi = |h: u64| match h {
            h if h == xbox => Some(0),
            h if h == ds => Some(-1),
            _ => None,
        };
        let ds_pad = VirtualPad {
            connected: true,
            non_xinput_slot: Some(0),
            hid_key: 0x054c_0ce6,
            ..Default::default()
        };
        let xb_pad = VirtualPad {
            connected: true,
            xinput_slot: Some(0),
            ..Default::default()
        };
        let snap = InputSnapshot {
            mode: InputMode::Virtual,
            ..Default::default()
        }
        .with_pads(&[ds_pad, xb_pad]);
        let owns =
            |h: u64| steam_input_owns_handle(&snap, h, gi(h), 0, gi, || list.as_slice().into());
        assert!(owns(ds));
        assert!(owns(xbox));
    }

    #[test]
    fn steam_input_split_screen_mixed_and_dual_non_xinput_isolation() {
        let (xbox, ds0, ds1) = (0xAA00u64, 0xBB00u64, 0xBB01u64);
        let ds_pad = |ord: u8, key: u64| VirtualPad {
            connected: true,
            non_xinput_slot: Some(ord),
            hid_key: key,
            ..Default::default()
        };
        let xb_pad = VirtualPad {
            connected: true,
            xinput_slot: Some(0),
            ..Default::default()
        };
        let snap_of = |p: VirtualPad| {
            InputSnapshot {
                mode: InputMode::Virtual,
                ..Default::default()
            }
            .with_pads(&[p])
        };

        // P1 DualSense (base = 0) + P2 Xbox (base = 1), Xbox listed first.
        let mixed = [xbox, ds0];
        let mixed_gi = |h: u64| if h == xbox { Some(0) } else { Some(-1) };
        let (p1_ds, p2_xb) = (snap_of(ds_pad(0, 0x1111)), snap_of(xb_pad));
        let owns = |s: &InputSnapshot,
                    h: u64,
                    base: usize,
                    list: &[u64],
                    gi: &dyn Fn(u64) -> Option<i32>| {
            steam_input_owns_handle(s, h, gi(h), base, gi, || std::borrow::Cow::Borrowed(list))
        };
        assert!(owns(&p1_ds, ds0, 0, &mixed, &mixed_gi));
        assert!(!owns(&p1_ds, xbox, 0, &mixed, &mixed_gi));
        assert!(!owns(&p2_xb, ds0, 1, &mixed, &mixed_gi));
        assert!(owns(&p2_xb, xbox, 1, &mixed, &mixed_gi));

        // P1 Xbox (base = 0) + P2 DualSense (base = 1): ordinal 0, not index 1.
        let (p1_xb, p2_ds) = (snap_of(xb_pad), snap_of(ds_pad(0, 0x2222)));
        assert!(owns(&p1_xb, xbox, 0, &mixed, &mixed_gi));
        assert!(!owns(&p1_xb, ds0, 0, &mixed, &mixed_gi));
        assert!(!owns(&p2_ds, xbox, 1, &mixed, &mixed_gi));
        assert!(owns(&p2_ds, ds0, 1, &mixed, &mixed_gi));

        // P1 DualSense #0 (base = 0) + P2 DualSense #1 (base = 1).
        let dual = [ds0, ds1];
        let dual_gi = |_: u64| Some(-1);
        let (p1_ds0, p2_ds1) = (snap_of(ds_pad(0, 0x1111)), snap_of(ds_pad(1, 0x2222)));
        assert!(owns(&p1_ds0, ds0, 0, &dual, &dual_gi));
        assert!(!owns(&p1_ds0, ds1, 0, &dual, &dual_gi));
        assert!(!owns(&p2_ds1, ds0, 1, &dual, &dual_gi));
        assert!(owns(&p2_ds1, ds1, 1, &dual, &dual_gi));
    }
}
