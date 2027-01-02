//! Controllers, read in the launcher's process (the game's own reads are held back by
//! the hook's padblock.rs while the overlay shows):
//!
//! - XInput (Xbox controllers, and anything Steam Input or DS4Windows presents as one),
//!   through `XInputGetStateEx` (ordinal 100) for the Guide button.
//! - HID, one reader thread per device: DualShock 4, DualSense, Switch Pro (Bluetooth's
//!   simple 0x3F report, and the full 0x30 report when something else has turned it on)
//!   and any other HID gamepad through the HID parser (buttons, hat, X/Y). Devices that
//!   are also XInput devices (`IG_` in their path) are skipped so they don't count twice.
//!
//! Every pad maps to one logical layout: south / east / west / north face buttons, the
//! shoulders, back / start / home, the stick clicks, the d-pad, both sticks and the
//! triggers. The overlay works with the buttons, the d-pad and the left stick; a
//! split-screen copy's virtual controller gets all of it (host/input_hub.rs). `Style` says which
//! glyphs to show for the pad that was used last. A Home press is noticed per pad
//! (`home_pressed`), so any connected controller opens the overlay, whatever the others
//! are holding. It counts only after that pad's Home was seen up: a pad that appears
//! with Home down (Steam Input swapping its own pad in as a Steam game starts), or Home
//! still down from closing Game Bar outside the game (`hold_home`), opens nothing.
//!
//! On Linux there's no XInput: every controller is an evdev device, read by
//! backend/linux/pads.rs into the same per-device entries (`Hid`) the HID readers fill.
//!
//! The scan and the readers are threads `Pads` owns (`Threads`): dropping it stops them
//! and waits for them (a reader blocked on a quiet device is woken), so none outlives it.
//! `readings` gives each controller apart, by seat, for a session that hands controllers
//! out by index (host/input_hub.rs); in a split-screen session seat `k` is player `k`'s,
//! and the session says which seats a controller may take (`set_open`: not a keyboard
//! player's). A controller takes a seat the first time it's used (a button, or a stick
//! or trigger pushed past half way), not when it's first seen: a controller app that
//! swaps its virtual pad as a game starts (a virtual Xbox pad for a virtual DualSense,
//! Steam Input's pad for the real one) can leave the old one plugged in and idle, and
//! that one mustn't take a player's seat. One pad read twice (a remapper's virtual pad
//! and the real one under it, both pressed at once with the same buttons) takes one
//! seat: the other is its twin, and takes the seat over if the first goes. A controller
//! keeps its seat while it's away (asleep, out of battery, a wireless drop), found again
//! by its slot, path or serial number, so the next player's controller isn't handed to
//! its copy; a seat whose controller is away goes to a new controller only when no
//! other seat is free.

mod hid;
mod polling;
mod seats;
#[cfg(test)]
mod tests;
/// Shared gamepad types and button bitmasks used by `pad` and `wgi_pads`.
pub mod types;
mod worker;

pub(crate) use crate::pad_common::Hid;
pub use hid::friendly_name_for;
#[cfg(not(windows))]
use hid::xinput;
#[cfg(windows)]
use hid::xinput_pair;
use types::disambiguate_device_labels;
pub use types::{
    BACK, DOWN, DeviceInfo, DeviceKind, DevicePin, EAST, HOME, Haptic, LB, LEFT, LSTICK, NORTH,
    QUICK_ACCESS, RB, RIGHT, RSTICK, SOUTH, START, State, Style, TRIG_LT, TRIG_RT, UP, WEST, names,
};
use worker::ScanWorker;
#[cfg(test)]
pub(crate) use worker::TEST_WAKE_LOCK;
pub(crate) use worker::Threads;
#[cfg(any(windows, test))]
pub(crate) use worker::publish_hid_state;
pub use worker::{home_seq, input_seq, set_input_wake};

use peerparty_base::sync::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::wgi_pads::{WgiPad, WgiPads};

#[cfg(windows)]
static WIN_HOTPLUG_GEN: AtomicU64 = AtomicU64::new(0);

/// Called by Windows `WM_DEVICECHANGE` handling to invalidate the negative HID cache
/// and trigger an immediate controller rescan on the next `Pads::poll()`.
#[cfg(windows)]
pub(crate) fn notify_device_change() {
    hid::clear_non_gamepads();
    WIN_HOTPLUG_GEN.fetch_add(1, Ordering::Release);
}

/// `XInputGetStateEx`'s state: `XINPUT_STATE` and a DWORD of padding (20 bytes; a 16-byte
/// `XINPUT_STATE` buffer is overrun).
const STATE_LEN: usize = 20;

type GetStateFn = unsafe extern "system" fn(u32, *mut [u8; STATE_LEN]) -> u32;

/// `XINPUT_VIBRATION` for `XInputSetState`.
#[cfg(windows)]
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct XInputVibration {
    pub(super) left: u16,
    pub(super) right: u16,
}

#[cfg(windows)]
type SetStateFn = unsafe extern "system" fn(u32, *const XInputVibration) -> u32;

/// Minimum interval between consecutive `Haptic::Tick` XInput pulses (matches Linux).
#[cfg(windows)]
const XINPUT_MIN_TICK_GAP: Duration = Duration::from_millis(40);

/// One controller as the last poll read it (`Pads::readings`).
#[derive(Clone, Debug, PartialEq)]
pub struct Reading {
    /// "XInput slot 0", "HID 054c:0ce6": the log's name for it.
    pub name: String,
    /// Glyph style for UI button prompts.
    pub style: Style,
    /// Controller category (gamepad, wheel, flight stick, or joystick).
    pub kind: DeviceKind,
    /// Its buttons (the stick not folded in), sticks and triggers.
    pub state: State,
    /// An XInput pad: its slot and its `XINPUT_GAMEPAD` as XInput gave it.
    pub xinput: Option<(u32, [u8; 12])>,
    /// A HID pad's key (`input_shm::hid_key`); 0 for none, or when another pad read has
    /// the same one (two pads of a model without serial numbers can't be told apart).
    pub hid_key: u64,
    /// Stable `Windows.Gaming.Input` device identifier (`wgi_stable_id`, 0 when none).
    pub wgi_id: u64,
    /// True only while this seat's initial first-use claim button press is still active
    /// (cleared on release, after 2 s, or on swap/pre-seat/HID re-correlation).
    pub claim_press: bool,
}

/// How long `Threads::stop_all` waits for its threads before leaving the rest to end by
/// themselves (each checks `stop` after its next read).
const STOP_WAIT: Duration = Duration::from_millis(500);
/// Matches `OPENING_WITHIN_MS` in the hook: how long a first-use claim press stays eligible.
const CLAIM_PRESS_WINDOW: Duration = Duration::from_secs(2);

/// Which controller a seat holds (`Pads::readings`): an XInput slot, or a HID (evdev)
/// device by where it's plugged in and, when it has one no other device shares, its
/// serial number's key (`input_shm::hid_key`). The serial finds a pad again after it
/// was plugged back in elsewhere, or came back over Bluetooth on another path.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Seat {
    XInput(u32),
    Wgi(u64),
    Device { path: Arc<str>, serial: u64 },
}

impl Seat {
    /// Whether `other` is the same controller: the same slot, WGI id, path, or serial.
    fn same(&self, other: &Seat) -> bool {
        match (self, other) {
            (Seat::XInput(a), Seat::XInput(b)) => a == b,
            (Seat::Wgi(a), Seat::Wgi(b)) => a == b,
            (Seat::Device { path: p, serial: s }, Seat::Device { path: q, serial: t }) => {
                p == q || (*s != 0 && s == t)
            }
            _ => false,
        }
    }
}

/// Whether a seat may be given to a controller used for the first time (`Pads::set_open`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Open {
    /// Yes: a player who plays with a controller, or may.
    Yes,
    /// Only when no `Yes` seat is free: a player who may use a controller but has been
    /// playing with the keyboard and mouse.
    Later,
    /// Never: a player on the keyboard and mouse, or a copy that ended.
    No,
}

/// Whether two controllers' states read as one pad's seen twice: either matching non-zero
/// buttons, or matching decisive analog stick/trigger deflection when no buttons are down.
fn state_alike(a: State, b: State) -> bool {
    if a.buttons != 0 || b.buttons != 0 {
        return a.buttons != 0 && a.buttons == b.buttons;
    }
    const TOL: f32 = 0.2;
    a.in_use()
        && b.in_use()
        && (a.lx - b.lx).abs() <= TOL
        && (a.ly - b.ly).abs() <= TOL
        && (a.rx - b.rx).abs() <= TOL
        && (a.ry - b.ry).abs() <= TOL
        && (a.lt - b.lt).abs() <= TOL
        && (a.rt - b.rt).abs() <= TOL
}

/// Polls a twin may disagree with its pad in a row before it counts as a controller of
/// its own (about half a second): a second player who pressed the same button at the
/// same moment as the first, and was taken for the first's pad seen twice.
const TWIN_DISAGREES: u32 = 15;

/// A controller seen since `Pads` started, and what the last poll read of it.
#[derive(Clone, Debug)]
struct Known {
    id: Seat,
    /// "XInput slot 0", "HID 054c:0ce6": the log's name for it.
    name: String,
    style: Style,
    /// In use at the last poll (`State::in_use`).
    used: bool,
    buttons: u32,
    /// The poll at which a button went down or a stick/trigger crossed into use (`Pads::polls`).
    active_at: u64,
    /// Another controller this one is the same pad as (a remapper's virtual pad for a
    /// real one, or the real one under a remapper's): it takes no seat of its own.
    twin_of: Option<Seat>,
    /// Polls in a row it disagreed with that pad (`TWIN_DISAGREES`).
    disagrees: u32,
}

/// An XInput controller's HID side (`&IG_` in its path), read only to correlate each
/// XInput slot `0..3` with its exact `hid_instance_key` (never exposed as a separate seat).
#[cfg(windows)]
struct IgHid {
    path: String,
    vid: u16,
    pid: u16,
    product: String,
    ig_index: Option<u8>,
    inst_key: u64,
    state: Arc<Mutex<State>>,
    alive: Arc<AtomicBool>,
    /// True when backed by a live `ReadFile` reader thread; false for metadata-only
    /// fallbacks opened without `GENERIC_READ` (which must be pruned when absent from
    /// `hid_paths()` and retried on subsequent scans).
    readable: bool,
}

/// Cached last-poll snapshot of an alive `Hid` device, parallel to `hid_meta`.
#[derive(Clone, Copy)]
struct HidSnap {
    vid: u16,
    pid: u16,
    style: Style,
    kind: DeviceKind,
    state: State,
}

/// One controller as this poll read it.
struct Live {
    id: Seat,
    pin: DevicePin,
    name: Arc<str>,
    style: Style,
    kind: DeviceKind,
    state: State,
    /// Its stick as a d-pad direction (`State::stick`).
    dir: u32,
    /// Home went down (after it was seen up).
    home: bool,
}

/// What one seat holds now, for the overlay's list of this PC's players.
#[derive(Clone, Debug, PartialEq)]
pub struct SeatInfo {
    /// Glyph style for UI button prompts.
    pub style: Style,
    /// "XInput slot 0", "HID 054c:0ce6".
    pub name: String,
    /// Connected now (a seat keeps a controller that went away, for its return).
    pub here: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct DeviceListGate {
    input_seq: u64,
    hid_gen: u64,
    hid_active_sig: u64,
    wgi_gen: u64,
    wgi_twin_sig: u64,
    connected: [bool; 4],
    x_active: [bool; 4],
}

/// Polls and tracks seats for all connected XInput, HID/evdev, and WGI controllers.
pub struct Pads {
    xinput: Option<GetStateFn>,
    #[cfg(windows)]
    xinput_set: Option<SetStateFn>,
    #[cfg(windows)]
    x_rumble_until: Option<(u32, Instant)>,
    #[cfg(windows)]
    x_last_tick: Option<Instant>,
    #[cfg(windows)]
    x_last_active: Option<u32>,
    /// Each seat's controller, None for a seat no controller holds: a controller's index
    /// in `per` and `readings` is its seat. In a split-screen session seat `k` is pane
    /// `k`'s (`set_open`); a copy alone hands seats out in the order controllers are
    /// first used.
    seats: Vec<Option<Seat>>,
    /// When each seat was claimed by an in-game button press (`first_use`), cleared once
    /// buttons return to rest, after `CLAIM_PRESS_WINDOW`, or on non-claim seat changes.
    claim_press: Vec<Option<Instant>>,
    /// Boot-placed `Auto` seats waiting on first real input (`tentative[k] == true`):
    /// still eligible to migrate to another open seat if their pane plays KB/M first.
    tentative: Vec<bool>,
    /// Live connected controller count observed on the last `place()` call.
    last_live_count: usize,
    /// Which seats a controller used for the first time may take (`set_open`); empty:
    /// any, a new one at the end when they're all held.
    open: Vec<Open>,
    /// Specific physical devices pinned per seat (`set_pins`).
    pins: Vec<Option<DevicePin>>,
    /// Seats explicitly configured for a controller (`set_explicit_pads`): pre-seated
    /// once the device scan finishes if unambiguous.
    explicit_pads: Vec<bool>,
    /// Every controller seen, seated or not.
    known: Vec<Known>,
    /// Polls so far (`Known::pressed_at`).
    polls: u64,
    /// When each XInput slot was last tried while disconnected (a call on an empty slot
    /// is slow, so those are tried every two seconds).
    tried: [Option<Instant>; 4],
    connected: [bool; 4],
    /// Cached product names for connected XInput slots (resolved lazily on connect).
    x_products: [Option<String>; 4],
    /// Cached `(vid, pid)` from `XInputGetCapabilitiesEx` per XInput slot.
    x_ids: [Option<(u16, u16)>; 4],
    /// Correlated `&IG_` HID instance key per XInput slot (0 when unknown), and whether
    /// it was verified uniquely or via live input rather than assigned tentatively.
    x_hid_keys: [u64; 4],
    x_hid_locked: [bool; 4],
    /// Background readers for `&IG_` HID sides used only to pair XInput slots with their
    /// Raw Input / HID device identity.
    #[cfg(windows)]
    x_ig: Arc<Mutex<Vec<IgHid>>>,
    /// Last `(WIN_HOTPLUG_GEN, hid_gen)` observed by `correlate_xinput_hid()`.
    #[cfg(windows)]
    x_ig_sync_gen: (u64, u64),
    /// Logged once when WGI overflow activates or boot pre-seating defers to first use.
    wgi_overflow_logged: bool,
    preseat_defer_logged: bool,
    /// Extended Xbox / GIP controllers via `Windows.Gaming.Input` (for 5+ controllers).
    wgi: WgiPads,
    wgi_snap: Arc<Vec<WgiPad>>,
    wgi_gen: u64,
    wgi_stick: HashMap<u64, u32>,
    wgi_names: HashMap<(u64, u16, u16, usize), Arc<str>>,
    hid: Arc<Mutex<Vec<Hid>>>,
    #[cfg(target_os = "linux")]
    hid_last_active: Option<String>,
    hotplug_dirty: Arc<AtomicBool>,
    #[cfg(target_os = "linux")]
    hotplug_active: Arc<AtomicBool>,
    #[cfg(windows)]
    win_hotplug_gen: u64,
    last_scan: Option<Instant>,
    /// Single parked background scan worker thread (`peerparty-pad-scan`).
    scanner: ScanWorker,
    /// The scan's and the readers' threads, stopped and joined when this is dropped.
    threads: Arc<Threads>,
    /// What each XInput slot read at the last poll (`readings`), decoded and as it came.
    x_state: [State; 4],
    x_raw: [[u8; 12]; 4],
    /// The first HID scan has finished (until then `found` may be missing HID pads).
    scanned: Arc<AtomicBool>,
    /// Glyph style of the most recently active controller.
    pub style: Style,
    last_buttons: u32,
    /// Home was down at the last poll, or hasn't been seen up yet, per XInput slot.
    x_home: [bool; 4],
    /// The direction each XInput pad's stick gave at the last poll (`State::stick`).
    x_stick: [u32; 4],
    /// Each seat's controller's buttons at the last poll, the stick folded into the
    /// d-pad (0 for one away now): a split-screen player's overlay reads their own.
    pub per: Vec<u32>,
    /// Strongest deflected right-stick vertical axis across connected pads (`-1.0..=1.0`,
    /// up positive, `0.0` within deadzone) for smooth controller page scrolling in the UI.
    pub right_stick_y: f32,
    /// Digital LT/RT trigger state (`TRIG_LT | TRIG_RT`, with hysteresis) across connected
    /// pads for Library page-jump navigation.
    pub triggers: u8,
    /// The buttons of the controllers in use that hold no seat (more controllers than
    /// players, or none of the seats open): the focused player's overlay reads them.
    pub spare: u32,
    /// Every controller whose Home went down since the last poll: its seat (None for one
    /// without) and its name for the log (two players can press at once).
    pub homes: Vec<(Option<usize>, String)>,
    /// Controllers that took a seat during the last poll: `(seat, name)`.
    pub newly_seated: Vec<(usize, String)>,
    /// Tentative boot-placed Auto seats confirmed by first real input during the last poll.
    pub newly_confirmed: Vec<(usize, String)>,
    /// What the last poll decided about seats besides that, for the game's log: a
    /// controller taken for another one seen twice, a seat handed on.
    pub notes: Vec<String>,
    /// Reusable scratch buffer for `poll()` so hot-path polling allocates nothing.
    live_buf: Vec<Live>,
    /// Preformatted XInput slot names (`"XInput slot 0"`..`"XInput slot 3"`).
    x_names: [Arc<str>; 4],
    /// Cached `(Seat, pin_key, hid_key)` per alive `Hid`, refreshed only when `hid_gen` or list len changes.
    hid_gen: Arc<AtomicU64>,
    hid_meta_gen: u64,
    hid_meta_sig: u64,
    hid_meta: Vec<(Seat, u64, u64)>,
    /// Last `input_seq()` observed when refreshing `hid_states` under per-device locks.
    hid_input_seq: u64,
    /// Last-poll HID state snapshot parallel to `hid_meta`.
    hid_states: Vec<HidSnap>,
    /// O(1) lookup from device path / non-zero serial to first index in `hid_meta`.
    hid_path_idx: HashMap<Arc<str>, usize>,
    hid_serial_idx: HashMap<u64, usize>,
    hid_active_sig: u64,
    /// Generation gate skipping idle `device_list_signature` scans.
    device_list_gate: Option<DeviceListGate>,
    /// Reusable snapshot buffer for `correlate_xinput_hid()` on Windows.
    #[cfg(windows)]
    ig_snap: Vec<(u16, u16, Option<u8>, u64, State)>,
}

impl Default for Pads {
    fn default() -> Self {
        Self::new()
    }
}

impl Pads {
    /// Whether this platform's `Pads` instance relies on periodic XInput polling (Windows
    /// when `xinput1_4.dll` / `xinput1_3.dll` loaded) rather than purely event-driven
    /// HID/evdev wakeups.
    pub fn uses_xinput_polling(&self) -> bool {
        self.xinput.is_some()
    }

    /// Zero-allocation fingerprint of connected controllers and seat assignments so
    /// idle UI views wake immediately on controller plug/unplug or seating changes.
    pub fn topology_sig(&self) -> u64 {
        let mut h =
            self.hid_meta_sig ^ (self.live_buf.len() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        h = h.rotate_left(7) ^ (self.seats.len() as u64);
        for (i, s) in self.seats.iter().enumerate() {
            if s.is_some() {
                h ^= 1u64 << (i & 63);
            }
        }
        h
    }

    /// Creates a new controller poller and starts platform hotplug watchers.
    pub fn new() -> Pads {
        let threads = Threads::new();
        let hotplug_dirty = Arc::new(AtomicBool::new(false));
        #[cfg(target_os = "linux")]
        let hotplug_active = {
            let active = Arc::new(AtomicBool::new(false));
            crate::linux_pads::watch_hotplug(hotplug_dirty.clone(), active.clone(), &threads);
            active
        };
        #[cfg(windows)]
        let (xinput, xinput_set) = xinput_pair();
        #[cfg(not(windows))]
        let xinput = xinput();
        Pads {
            xinput,
            #[cfg(windows)]
            xinput_set,
            #[cfg(windows)]
            x_rumble_until: None,
            #[cfg(windows)]
            x_last_tick: None,
            #[cfg(windows)]
            x_last_active: None,
            seats: Vec::new(),
            claim_press: Vec::new(),
            tentative: Vec::new(),
            last_live_count: 0,
            open: Vec::new(),
            pins: Vec::new(),
            explicit_pads: Vec::new(),
            known: Vec::new(),
            polls: 0,
            tried: [None; 4],
            connected: [false; 4],
            x_products: Default::default(),
            x_ids: [None; 4],
            x_hid_keys: [0; 4],
            x_hid_locked: [false; 4],
            #[cfg(windows)]
            x_ig: Arc::new(Mutex::new(Vec::new())),
            #[cfg(windows)]
            x_ig_sync_gen: (u64::MAX, u64::MAX),
            wgi_overflow_logged: false,
            preseat_defer_logged: false,
            wgi: WgiPads::start(),
            wgi_snap: Arc::new(Vec::new()),
            wgi_gen: 0,
            wgi_stick: HashMap::new(),
            wgi_names: HashMap::new(),
            hid: Arc::new(Mutex::new(Vec::new())),
            #[cfg(target_os = "linux")]
            hid_last_active: None,
            hotplug_dirty,
            #[cfg(target_os = "linux")]
            hotplug_active,
            #[cfg(windows)]
            win_hotplug_gen: WIN_HOTPLUG_GEN.load(Ordering::Acquire),
            last_scan: None,
            scanner: ScanWorker::new(),
            threads,
            x_state: [State::default(); 4],
            x_raw: [[0; 12]; 4],
            scanned: Arc::new(AtomicBool::new(false)),
            style: Style::Xbox,
            last_buttons: 0,
            x_home: [true; 4],
            x_stick: [0; 4],
            per: Vec::new(),
            right_stick_y: 0.0,
            triggers: 0,
            spare: 0,
            homes: Vec::new(),
            newly_seated: Vec::new(),
            newly_confirmed: Vec::new(),
            notes: Vec::new(),
            live_buf: Vec::new(),
            x_names: [
                Arc::from("XInput slot 0"),
                Arc::from("XInput slot 1"),
                Arc::from("XInput slot 2"),
                Arc::from("XInput slot 3"),
            ],
            hid_gen: Arc::new(AtomicU64::new(0)),
            hid_meta_gen: u64::MAX,
            hid_meta_sig: 0,
            hid_input_seq: u64::MAX,
            hid_meta: Vec::new(),
            hid_states: Vec::new(),
            hid_path_idx: HashMap::new(),
            hid_serial_idx: HashMap::new(),
            hid_active_sig: 0,
            device_list_gate: None,
            #[cfg(windows)]
            ig_snap: Vec::new(),
        }
    }

    /// Fires a subtle UI haptic pulse on the active controller when supported (Linux
    /// evdev `FF_RUMBLE` or Windows `XInputSetState`).
    #[cfg_attr(
        not(any(target_os = "linux", windows)),
        expect(unused_variables, reason = "used only on Linux and Windows")
    )]
    pub fn rumble(&mut self, haptic: Haptic) {
        #[cfg(target_os = "linux")]
        {
            let target = {
                let hid = self.hid.lock();
                let active = hid.iter().find(|h| {
                    h.alive.load(Ordering::Acquire) && h.ff.is_some() && h.state.lock().in_use()
                });
                active
                    .or_else(|| {
                        self.hid_last_active.as_deref().and_then(|path| {
                            hid.iter().find(|h| {
                                h.alive.load(Ordering::Acquire) && h.ff.is_some() && h.path == path
                            })
                        })
                    })
                    .or_else(|| {
                        hid.iter()
                            .find(|h| h.alive.load(Ordering::Acquire) && h.ff.is_some())
                    })
                    .and_then(|h| h.ff.clone())
            };
            if let Some(ff) = target {
                ff.lock().pulse(haptic);
            }
        }
        #[cfg(windows)]
        {
            let Some(set) = self.xinput_set else {
                return;
            };
            let now = Instant::now();
            if haptic == Haptic::Tick
                && self
                    .x_last_tick
                    .is_some_and(|t| now.saturating_duration_since(t) < XINPUT_MIN_TICK_GAP)
            {
                return;
            }
            let slot = (0..4u32)
                .find(|&s| {
                    self.connected.get(s as usize).copied().unwrap_or(false)
                        && self
                            .x_state
                            .get(s as usize)
                            .copied()
                            .is_some_and(State::in_use)
                })
                .or_else(|| {
                    self.x_last_active
                        .filter(|&s| self.connected.get(s as usize).copied().unwrap_or(false))
                })
                .or_else(|| {
                    (0..4u32).find(|&s| self.connected.get(s as usize).copied().unwrap_or(false))
                });
            let Some(slot) = slot else {
                return;
            };
            if let Some((prev_slot, _)) = self.x_rumble_until
                && prev_slot != slot
            {
                self.x_rumble_until = None;
                let zero = XInputVibration::default();
                // SAFETY: `set` is a loaded `XInputSetState` pointer and `zero` is a valid `XInputVibration`.
                unsafe { set(prev_slot, &zero) };
            }
            let (dur_ms, strong, weak) = haptic.params();
            let vib = XInputVibration {
                left: strong,
                right: weak,
            };
            // SAFETY: `set` is a loaded `XInputSetState` pointer and `vib` is a valid `XInputVibration`.
            let rc = unsafe { set(slot, &vib) };
            if rc == 0 {
                self.x_rumble_until = Some((slot, now + Duration::from_millis(u64::from(dur_ms))));
                if haptic == Haptic::Tick {
                    self.x_last_tick = Some(now);
                }
            }
        }
    }

    /// Stops any expired Windows XInput micro-haptic pulse (called every `Pads::poll`).
    pub fn tick_rumble(&mut self) {
        #[cfg(windows)]
        if let Some((slot, until)) = self.x_rumble_until {
            if !self.connected.get(slot as usize).copied().unwrap_or(false) {
                self.x_rumble_until = None;
            } else if Instant::now() >= until {
                self.x_rumble_until = None;
                if let Some(set) = self.xinput_set {
                    let zero = XInputVibration::default();
                    // SAFETY: `set` is a loaded `XInputSetState` pointer and `zero` is a valid `XInputVibration`.
                    unsafe { set(slot, &zero) };
                }
            }
        }
    }

    /// Immediately zeroes any active Windows XInput micro-haptic pulse (on blur or drop).
    pub fn stop_rumble(&mut self) {
        #[cfg(windows)]
        if let Some((slot, _)) = self.x_rumble_until.take()
            && let Some(set) = self.xinput_set
        {
            let zero = XInputVibration::default();
            // SAFETY: `set` is a loaded `XInputSetState` pointer and `zero` is a valid `XInputVibration`.
            unsafe { set(slot, &zero) };
        }
    }

    /// Updates `cached` with the latest `device_list()` only when connected devices or their
    /// active state changed, avoiding per-tick `Vec`/`String` allocations and idle HID locks.
    pub fn sync_device_list(
        &mut self,
        last_sig: &mut Option<u64>,
        cached: &mut Vec<DeviceInfo>,
    ) -> bool {
        let x_active = self.x_state.map(State::in_use);
        let mut wgi_twin_sig = 0u64;
        for k in &self.known {
            if let (Seat::Wgi(id), Some(Seat::XInput(slot))) = (&k.id, &k.twin_of) {
                wgi_twin_sig = wgi_twin_sig.wrapping_add(
                    id.wrapping_add(u64::from(*slot).wrapping_mul(0x9E37_79B9_7F4A_7C15))
                        .rotate_left(17)
                        .wrapping_mul(0xBF58_476D_1CE4_E5B9),
                );
            }
        }
        let gate = DeviceListGate {
            input_seq: input_seq(),
            hid_gen: self.hid_gen.load(Ordering::Acquire),
            hid_active_sig: self.hid_active_sig,
            wgi_gen: self.wgi_gen,
            wgi_twin_sig,
            connected: self.connected,
            x_active,
        };
        if last_sig.is_some() && self.device_list_gate == Some(gate) && self.x_products_ready() {
            return false;
        }
        if let Some(sig) = self.device_list_signature() {
            self.device_list_gate = Some(gate);
            if *last_sig == Some(sig) {
                return false;
            }
        }
        let now_devs = self.device_list();
        *last_sig = self.device_list_signature();
        if last_sig.is_some() {
            self.device_list_gate = Some(gate);
        }
        if now_devs == *cached {
            return false;
        }
        *cached = now_devs;
        true
    }

    fn x_products_ready(&self) -> bool {
        self.xinput.is_none()
            || (0..4usize).all(|i| {
                !self.connected.get(i).copied().unwrap_or(false)
                    || self.x_products.get(i).is_some_and(Option::is_some)
            })
    }

    pub(super) fn trigger_scan(&mut self) {
        self.scanner.trigger(
            &self.hid,
            #[cfg(windows)]
            &self.x_ig,
            &self.scanned,
            &self.hid_gen,
            &self.threads,
        );
    }

    pub(super) fn hotplug_active(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            self.hotplug_active.load(Ordering::Acquire)
        }
        #[cfg(windows)]
        {
            crate::pad_common::raw_hotplug_active()
        }
        #[cfg(not(any(target_os = "linux", windows)))]
        {
            false
        }
    }

    /// Schedules an immediate controller rescan on the next `poll()` and clears any
    /// stale rumble state (used after OS sleep/wake or returning to the foreground).
    pub fn request_rescan(&mut self) {
        self.stop_rumble();
        self.last_scan = None;
        #[cfg(windows)]
        hid::clear_non_gamepads();
        #[cfg(target_os = "linux")]
        crate::linux_pads::clear_non_gamepads();
        self.hotplug_dirty.store(true, Ordering::Release);
    }

    fn poll_wgi_overflow(&mut self, live: &mut Vec<Live>) {
        // Extended Xbox / GIP controllers beyond XInput's 4-slot cap (`Windows.Gaming.Input`).
        // Exposed when more WGI gamepads exist than live XInput slots (after waking any
        // backed-off XInput slots above), or when explicitly pinned or already seated. Any
        // WGI mirror of an XInput 0..3 pad appears after it in `live`, so `first_use` twin
        // detection suppresses duplicates automatically.
        let x_count = self.connected.iter().filter(|&&c| c).count();
        let wgi_overflow = self.wgi_snap.len() > x_count;
        if wgi_overflow && !self.wgi_overflow_logged {
            self.wgi_overflow_logged = true;
            self.notes.push(format!(
                "input: WGI overflow active ({} WGI gamepads, {x_count} XInput slots)",
                self.wgi_snap.len()
            ));
        } else if !wgi_overflow {
            self.wgi_overflow_logged = false;
        }
        self.wgi_stick
            .retain(|id, _| self.wgi_snap.iter().any(|w| w.id == *id));
        self.wgi_names.retain(|(id, vid, pid, idx), _| {
            self.wgi_snap
                .get(*idx)
                .is_some_and(|w| w.id == *id && w.vid == *vid && w.pid == *pid)
        });
        for (idx, w) in self.wgi_snap.iter().enumerate() {
            let pinned = self.pins.contains(&Some(DevicePin::Wgi(w.id)));
            let seated = self
                .seats
                .iter()
                .any(|s| matches!(s, Some(Seat::Wgi(id)) if *id == w.id));
            if !wgi_overflow && !pinned && !seated {
                continue;
            }
            let entry = self.wgi_stick.entry(w.id).or_insert(0);
            *entry = w.state.stick(*entry);
            let dir = *entry;
            let name = Arc::clone(
                self.wgi_names
                    .entry((w.id, w.vid, w.pid, idx))
                    .or_insert_with(|| {
                        Arc::from(if w.vid != 0 || w.pid != 0 {
                            format!("WGI {:04x}:{:04x} #{}", w.vid, w.pid, idx + 1)
                        } else {
                            format!("WGI gamepad #{}", idx + 1)
                        })
                    }),
            );
            live.push(Live {
                id: Seat::Wgi(w.id),
                pin: DevicePin::Wgi(w.id),
                name,
                style: Style::Xbox,
                kind: DeviceKind::Gamepad,
                state: w.state,
                dir,
                home: false,
            });
        }
    }

    fn expire_claim_presses(&mut self, live: &[Live]) {
        self.claim_press.resize(self.seats.len(), None);
        let now = std::time::Instant::now();
        for (k, seat) in self.seats.iter().enumerate() {
            let Some(at) = self.claim_press.get(k).copied().flatten() else {
                continue;
            };
            let expired = now.saturating_duration_since(at) >= CLAIM_PRESS_WINDOW;
            let released = seat
                .as_ref()
                .and_then(|s| live.iter().find(|l| l.id.same(s)))
                .is_none_or(|l| l.state.buttons == 0);
            if (expired || released)
                && let Some(slot) = self.claim_press.get_mut(k)
            {
                *slot = None;
            }
        }
    }

    /// Rebuilds O(1) path and non-zero serial indices parallel to `hid_meta`.
    fn rebuild_hid_indices(
        hid_meta: &[(Seat, u64, u64)],
        hid_path_idx: &mut HashMap<Arc<str>, usize>,
        hid_serial_idx: &mut HashMap<u64, usize>,
    ) {
        hid_path_idx.clear();
        hid_serial_idx.clear();
        for (idx, (seat, _, _)) in hid_meta.iter().enumerate() {
            if let Seat::Device { path, serial } = seat {
                hid_path_idx.entry(Arc::clone(path)).or_insert(idx);
                if *serial != 0 {
                    hid_serial_idx.entry(*serial).or_insert(idx);
                }
            }
        }
    }

    /// Reads a `Seat::Device` from the last-poll snapshot without locking `self.hid`.
    fn hid_snapshot_reading(
        &self,
        s: &Seat,
        with_names: bool,
        claim_press: bool,
    ) -> Option<Reading> {
        let Seat::Device { path, serial } = s else {
            return None;
        };
        let by_path = self.hid_path_idx.get(path).copied();
        let by_serial = (*serial != 0)
            .then(|| self.hid_serial_idx.get(serial).copied())
            .flatten();
        let idx = match (by_path, by_serial) {
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) | (None, Some(a)) => a,
            (None, None) => return None,
        };
        let snap = self.hid_states.get(idx)?;
        let hid_key = if !cfg!(windows) {
            0
        } else {
            self.hid_meta.get(idx).map_or(0, |&(_, _, k)| k)
        };
        Some(Reading {
            name: if with_names {
                format!("HID {:04x}:{:04x}", snap.vid, snap.pid)
            } else {
                String::new()
            },
            style: snap.style,
            kind: snap.kind,
            state: snap.state,
            xinput: None,
            hid_key,
            wgi_id: 0,
            claim_press,
        })
    }
}

/// Locked fallback used by `fill_readings` when `hid_meta_gen != hid_gen`.
fn hid_reading_locked(
    hid: &[Hid],
    hid_meta: &[(Seat, u64, u64)],
    s: &Seat,
    with_names: bool,
    claim_press: bool,
) -> Option<Reading> {
    hid.iter()
        .enumerate()
        .find(|(_, h)| h.alive.load(Ordering::Relaxed) && seats::same_device_seat(h, hid, s))
        .map(|(idx, h)| Reading {
            name: if with_names {
                format!("HID {:04x}:{:04x}", h.vid, h.pid)
            } else {
                String::new()
            },
            style: h.style,
            kind: h.kind,
            state: *h.state.lock(),
            xinput: None,
            // Linux evdev hashes never match Wine HID paths inside Proton.
            hid_key: if !cfg!(windows) {
                0
            } else {
                hid_meta
                    .get(idx)
                    .filter(|(st, _, _)| st == s)
                    .map_or_else(|| h.key(hid), |&(_, _, k)| k)
            },
            wgi_id: 0,
            claim_press,
        })
}

impl Drop for Pads {
    /// Stops any active rumble, the scan, and the readers, and waits for them (bounded by
    /// `STOP_WAIT` so a blocked device probe cannot stall session teardown).
    fn drop(&mut self) {
        self.stop_rumble();
        self.threads.stop.store(true, Ordering::Release);
        self.scanner.stop(STOP_WAIT);
        self.threads.stop_all(STOP_WAIT);
    }
}

/// Shared keys cannot identify a device, so both fall back to the virtual pad.
fn unique_keys(mut readings: &mut [Option<Reading>]) {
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
