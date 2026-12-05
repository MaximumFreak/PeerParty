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

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::wgi_pads::{WgiPad, WgiPads};

pub const SOUTH: u32 = 1 << 0;
pub const EAST: u32 = 1 << 1;
pub const WEST: u32 = 1 << 2;
pub const NORTH: u32 = 1 << 3;
pub const LB: u32 = 1 << 4;
pub const RB: u32 = 1 << 5;
pub const BACK: u32 = 1 << 6;
pub const START: u32 = 1 << 7;
pub const HOME: u32 = 1 << 8;
pub const UP: u32 = 1 << 9;
pub const DOWN: u32 = 1 << 10;
pub const LEFT: u32 = 1 << 11;
pub const RIGHT: u32 = 1 << 12;
/// The stick clicks (L3 / R3).
pub const LSTICK: u32 = 1 << 13;
pub const RSTICK: u32 = 1 << 14;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Style {
    #[default]
    Xbox,
    PlayStation,
    Nintendo,
}

/// What kind of physical controller a device is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum DeviceKind {
    #[default]
    Gamepad,
    Wheel,
    FlightStick,
    Joystick,
}

/// A specific physical controller pinned to a player (`--inputs xinput:0,wgi:...,hid:...`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DevicePin {
    XInput(u32),
    Wgi(u64),
    Hid(u64),
}

impl DevicePin {
    /// Parses a pin token: `xinput:0..3`, `wgi:<hex>`, or `hid:<hex>`.
    pub fn parse(raw: &str) -> Option<DevicePin> {
        let s = raw.trim().to_ascii_lowercase();
        let (kind, val) = s.split_once(':')?;
        match kind {
            "xinput" | "xi" => {
                let slot: u32 = val.parse().ok()?;
                (slot < 4).then_some(DevicePin::XInput(slot))
            }
            "wgi" => {
                let id = u64::from_str_radix(val, 16).ok()?;
                (id != 0).then_some(DevicePin::Wgi(id))
            }
            "hid" => {
                let key = u64::from_str_radix(val, 16).ok()?;
                (key != 0).then_some(DevicePin::Hid(key))
            }
            _ => None,
        }
    }

    /// Canonical token for `--inputs` and `ui.json`.
    pub fn to_token(self) -> String {
        match self {
            DevicePin::XInput(slot) => format!("xinput:{slot}"),
            DevicePin::Wgi(id) => format!("wgi:{id:016x}"),
            DevicePin::Hid(key) => format!("hid:{key:016x}"),
        }
    }
}

/// A live connected controller, wheel, or flight stick for the launcher UI device picker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceInfo {
    /// Canonical pin token (`DevicePin::to_token`).
    pub id: String,
    /// Friendly name ("Xbox Wireless Controller", "Racing wheel", ...).
    pub label: String,
    /// Short badge ("XInput 1", "Extended #5", "PlayStation", "Wheel", "Flight", ...).
    pub badge: String,
    pub kind: DeviceKind,
    pub style: Style,
    /// Currently receiving input (button down, stick/wheel deflected, or trigger/pedal pressed).
    pub active: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct State {
    pub buttons: u32,
    /// Left stick, -1..1, up positive.
    pub lx: f32,
    pub ly: f32,
    /// Right stick, the same way.
    pub rx: f32,
    pub ry: f32,
    /// Triggers, 0 (released) to 1.
    pub lt: f32,
    pub rt: f32,
}

impl State {
    /// Whether a player is using the controller: a button down, or a stick or trigger
    /// pushed past half way (a resting stick's drift doesn't count).
    pub fn in_use(self) -> bool {
        self.buttons != 0 || [self.lx, self.ly, self.rx, self.ry].iter().any(|v| v.abs() > 0.5) || self.lt > 0.5 || self.rt > 0.5
    }

    /// Like `in_use`, but ignores D-pad directions and Left Stick movement so
    /// navigating overlay/shell UI with a controller doesn't light it up as active.
    pub fn in_use_non_nav(self) -> bool {
        let non_dir = self.buttons & !(UP | DOWN | LEFT | RIGHT);
        non_dir != 0 || self.rx.abs() > 0.5 || self.ry.abs() > 0.5 || self.lt > 0.5 || self.rt > 0.5
    }

    /// The buttons, with the stick as the d-pad (`stick`, from rest).
    pub fn with_stick(self) -> u32 {
        self.buttons | self.stick(0)
    }

    /// The stick as one d-pad direction: the axis pushed further, so a diagonal push
    /// doesn't press two (and switch a tab while moving down a list). It presses past
    /// half way and lets go under 0.35, so a stick resting near the line doesn't flicker
    /// between pressed and not. `held`: the direction it gave at the last poll.
    pub fn stick(self, held: u32) -> u32 {
        let along = |d: u32| match d {
            UP => self.ly,
            DOWN => -self.ly,
            LEFT => -self.lx,
            RIGHT => self.lx,
            _ => 0.0,
        };
        if held != 0 && along(held) > 0.35 {
            return held;
        }
        let (x, y) = if self.lx.abs() >= self.ly.abs() { (self.lx, 0.0) } else { (0.0, self.ly) };
        match () {
            _ if x > 0.5 => RIGHT,
            _ if x < -0.5 => LEFT,
            _ if y > 0.5 => UP,
            _ if y < -0.5 => DOWN,
            _ => 0,
        }
    }
}

/// Appends `" #1"`, `" #2"`, ... to any controllers that share an identical display
/// label so multiple identical gamepads are distinguishable in the sidebar and live panes.
fn disambiguate_device_labels(devs: &mut [DeviceInfo]) {
    let mut counts = std::collections::HashMap::<String, usize>::new();
    for d in devs.iter() {
        *counts.entry(d.label.clone()).or_insert(0) += 1;
    }
    let mut seen = std::collections::HashMap::<String, usize>::new();
    for d in devs.iter_mut() {
        if counts.get(&d.label).copied().unwrap_or(0) > 1 {
            let n = seen.entry(d.label.clone()).or_insert(0);
            *n += 1;
            d.label = format!("{} #{}", d.label, *n);
        }
    }
}

/// `XInputGetStateEx`'s state: `XINPUT_STATE` and a DWORD of padding (20 bytes; a 16-byte
/// `XINPUT_STATE` buffer is overrun).
const STATE_LEN: usize = 20;

type GetStateFn = unsafe extern "system" fn(u32, *mut [u8; STATE_LEN]) -> u32;

/// One controller read on a thread of its own: a HID device on Windows, an evdev one on
/// Linux. The thread writes `state` and clears `alive` when the device goes.
pub(crate) struct Hid {
    pub(crate) path: String,
    pub(crate) vid: u16,
    pub(crate) pid: u16,
    /// Its product name, as the device gives it ("" for none).
    pub(crate) product: String,
    pub(crate) style: Style,
    pub(crate) kind: DeviceKind,
    pub(crate) state: Arc<Mutex<State>>,
    pub(crate) alive: Arc<AtomicBool>,
    /// Home was down at the last poll, or hasn't been seen up yet.
    pub(crate) home: bool,
    /// The direction its stick gave at the last poll (`State::stick`).
    pub(crate) stick: u32,
    /// Its keys for the game's hook: by its serial number (`input_shm::hid_key`, 0 when
    /// it has none) and by where it's plugged in (`input_shm::hid_instance_key`, 0 when
    /// its path isn't a HID one). `key` picks one.
    pub(crate) serial_key: u64,
    pub(crate) inst_key: u64,
}

impl Hid {
    /// The key the game's hook knows this device by: its serial's, unless it has none
    /// or another device in `all` has the same (two identical pads with one serial
    /// number), then where it's plugged in. 0 when neither can be had.
    pub(crate) fn key(&self, all: &[Hid]) -> u64 {
        let shared = all.iter().any(|o| !Arc::ptr_eq(&o.alive, &self.alive) && o.alive.load(Ordering::Relaxed) && o.serial_key == self.serial_key);
        if self.serial_key != 0 && !shared { self.serial_key } else { self.inst_key }
    }
}

/// One controller as the last poll read it (`Pads::readings`).
#[derive(Clone, Debug, PartialEq)]
pub struct Reading {
    /// "XInput slot 0", "HID 054c:0ce6": the log's name for it.
    pub name: String,
    pub style: Style,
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

/// The threads reading controllers: a flag that asks them to end, and their handles,
/// joined by `stop_all` (which `Pads` calls when it's dropped).
pub(crate) struct Threads {
    stop: AtomicBool,
    handles: Mutex<Vec<JoinHandle<()>>>,
}

impl Threads {
    pub(crate) fn new() -> Arc<Threads> {
        Arc::new(Threads { stop: AtomicBool::new(false), handles: Mutex::new(Vec::new()) })
    }

    /// Whether the threads have been asked to end.
    pub(crate) fn stopping(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    /// Runs `f` on a thread of its own, kept to be joined; false (nothing started) once
    /// stopping, or when the thread can't start.
    pub(crate) fn spawn(&self, name: &str, f: impl FnOnce() + Send + 'static) -> bool {
        if self.stopping() {
            return false;
        }
        let Ok(t) = std::thread::Builder::new().name(name.into()).spawn(f) else { return false };
        let mut handles = self.handles.lock().unwrap_or_else(|e| e.into_inner());
        // The ones that ended (their device went) are joined as new ones start.
        let (done, running): (Vec<_>, Vec<_>) = std::mem::take(&mut *handles).into_iter().partition(|t| t.is_finished());
        *handles = running;
        handles.push(t);
        drop(handles);
        for t in done {
            let _ = t.join();
        }
        true
    }

    /// Asks every thread to end, wakes the ones blocked reading a quiet device, and
    /// waits for them (at most `wait`). Whether all of them ended.
    pub(crate) fn stop_all(&self, wait: Duration) -> bool {
        self.stop.store(true, Ordering::Release);
        let until = Instant::now() + wait;
        let mut handles = std::mem::take(&mut *self.handles.lock().unwrap_or_else(|e| e.into_inner()));
        loop {
            let (done, running): (Vec<_>, Vec<_>) = handles.into_iter().partition(|t| t.is_finished());
            for t in done {
                let _ = t.join();
            }
            handles = running;
            if handles.is_empty() {
                return true;
            }
            if Instant::now() >= until {
                // Left to end by themselves at their next read.
                return false;
            }
            for t in &handles {
                wake(t);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

/// Ends a reader's blocked `ReadFile` (it then sees `stop`). One between reads isn't
/// blocked: it sees `stop` itself, and this is tried again until it has ended.
#[cfg(windows)]
fn wake(t: &JoinHandle<()>) {
    use std::os::windows::io::AsRawHandle;
    unsafe { windows_sys::Win32::System::IO::CancelSynchronousIo(t.as_raw_handle() as _) };
}

/// Linux's readers wait in `poll` with a timeout, and see `stop` by themselves.
#[cfg(not(windows))]
fn wake(_t: &JoinHandle<()>) {}

/// Which controller a seat holds (`Pads::readings`): an XInput slot, or a HID (evdev)
/// device by where it's plugged in and, when it has one no other device shares, its
/// serial number's key (`input_shm::hid_key`). The serial finds a pad again after it
/// was plugged back in elsewhere, or came back over Bluetooth on another path.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Seat {
    XInput(u32),
    Wgi(u64),
    Device { path: String, serial: u64 },
}

impl Seat {
    /// Whether `other` is the same controller: the same slot, WGI id, path, or serial.
    fn same(&self, other: &Seat) -> bool {
        match (self, other) {
            (Seat::XInput(a), Seat::XInput(b)) => a == b,
            (Seat::Wgi(a), Seat::Wgi(b)) => a == b,
            (Seat::Device { path: p, serial: s }, Seat::Device { path: q, serial: t }) => p == q || (*s != 0 && s == t),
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
}

/// One controller as this poll read it.
struct Live {
    id: Seat,
    pin: DevicePin,
    name: String,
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
    pub style: Style,
    /// "XInput slot 0", "HID 054c:0ce6".
    pub name: String,
    /// Connected now (a seat keeps a controller that went away, for its return).
    pub here: bool,
}

pub struct Pads {
    xinput: Option<GetStateFn>,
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
    /// Logged once when WGI overflow activates or boot pre-seating defers to first use.
    wgi_overflow_logged: bool,
    preseat_defer_logged: bool,
    /// Extended Xbox / GIP controllers via `Windows.Gaming.Input` (for 5+ controllers).
    wgi: WgiPads,
    wgi_snap: Vec<WgiPad>,
    wgi_stick: HashMap<u64, u32>,
    hid: Arc<Mutex<Vec<Hid>>>,
    last_scan: Option<Instant>,
    /// The scan running now, if one is (one at a time).
    scan: Option<JoinHandle<()>>,
    /// The scan's and the readers' threads, stopped and joined when this is dropped.
    threads: Arc<Threads>,
    /// What each XInput slot read at the last poll (`readings`), decoded and as it came.
    x_state: [State; 4],
    x_raw: [[u8; 12]; 4],
    /// The first HID scan has finished (until then `found` may be missing HID pads).
    scanned: Arc<AtomicBool>,
    pub style: Style,
    last_buttons: u32,
    /// Home was down at the last poll, or hasn't been seen up yet, per XInput slot.
    x_home: [bool; 4],
    /// The direction each XInput pad's stick gave at the last poll (`State::stick`).
    x_stick: [u32; 4],
    /// Each seat's controller's buttons at the last poll, the stick folded into the
    /// d-pad (0 for one away now): a split-screen player's overlay reads their own.
    pub per: Vec<u32>,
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
}

impl Pads {
    pub fn new() -> Pads {
        Pads {
            xinput: xinput(),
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
            wgi_overflow_logged: false,
            preseat_defer_logged: false,
            wgi: WgiPads::start(),
            wgi_snap: Vec::new(),
            wgi_stick: HashMap::new(),
            hid: Arc::new(Mutex::new(Vec::new())),
            last_scan: None,
            scan: None,
            threads: Threads::new(),
            x_state: [State::default(); 4],
            x_raw: [[0; 12]; 4],
            scanned: Arc::new(AtomicBool::new(false)),
            style: Style::Xbox,
            last_buttons: 0,
            x_home: [true; 4],
            x_stick: [0; 4],
            per: Vec::new(),
            spare: 0,
            homes: Vec::new(),
            newly_seated: Vec::new(),
            newly_confirmed: Vec::new(),
            notes: Vec::new(),
        }
    }

    /// Home held on every controller: it has to come up before it counts again.
    pub fn hold_home(&mut self) {
        self.x_home = [true; 4];
        for h in self.hid.lock().unwrap().iter_mut() {
            h.home = true;
        }
    }

    /// Clears the 2-second disconnect backoff on empty XInput slots (called when Windows
    /// reports `WM_DEVICECHANGE` so waking wireless controllers appear immediately).
    pub fn wake_xinput(&mut self) {
        self.tried = [None; 4];
    }

    fn clear_claim_press(&mut self, k: usize) {
        if let Some(c) = self.claim_press.get_mut(k) {
            *c = None;
        }
    }

    /// A split-screen session's seats, one per pane: which of them a controller used for
    /// the first time may take. A seat that turns `No` lets its controller go (it takes
    /// another seat at its next use, if one is open).
    pub fn set_open(&mut self, open: Vec<Open>) {
        if self.seats.len() < open.len() {
            self.seats.resize(open.len(), None);
        }
        self.claim_press.resize(self.seats.len(), None);
        self.tentative.resize(self.seats.len(), false);
        for (k, o) in open.iter().enumerate() {
            if *o == Open::No && self.seats[k].is_some() {
                let name = self.name_of(self.seats[k].as_ref());
                self.seats[k] = None;
                self.tentative[k] = false;
                self.clear_claim_press(k);
                self.notes.push(format!("input: {name} let go of seat {k}: that player takes no controller now"));
            }
        }
        self.open = open;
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
                if let Some(seat) = self.seats.get(old).cloned().flatten() {
                    new_seats[new] = Some(seat);
                }
                if let Some(claim) = self.claim_press.get(old).copied().flatten() {
                    new_claims[new] = Some(claim);
                }
                if let Some(&t) = self.tentative.get(old) {
                    new_tentative[new] = t;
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
        self.tentative.get(k).copied().unwrap_or(false) && self.seats.get(k).is_some_and(Option::is_some)
    }

    /// Whether at least one physical controller is currently connected on this PC.
    pub fn has_any_physical_pad(&self) -> bool {
        self.last_live_count > 0
            || self.connected.iter().any(|&c| c)
            || !self.wgi_snap.is_empty()
            || self.hid.lock().unwrap().iter().any(|h| h.alive.load(Ordering::Relaxed))
    }

    /// Runs/waits for the initial HID + `&IG_` device scan synchronously (bounded to
    /// `timeout`), then performs an immediate poll so pinned, explicit, and tentative Auto
    /// seats (including correlated `&IG_` `hid_key`s) are ready before launching copy 0.
    pub fn scan_initial(&mut self, timeout: Duration) {
        let start = Instant::now();
        if !self.scanned() && self.scan.is_none() {
            self.last_scan = Some(start);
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
        while !self.scanned() && start.elapsed() < timeout {
            std::thread::sleep(Duration::from_millis(5));
        }
        if self.scan.as_ref().is_some_and(|t| t.is_finished())
            && let Some(t) = self.scan.take()
        {
            let _ = t.join();
        }
        self.poll();
        let x_count = self.connected.iter().filter(|&&c| c).count();
        let hid_count = self.hid.lock().unwrap().iter().filter(|h| h.alive.load(Ordering::Relaxed)).count();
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
                && self.seats[k].is_none()
        })?;
        let seat = self.seats[from_seat].take()?;
        let name = self.name_of(Some(&seat));
        self.tentative[from_seat] = false;
        self.clear_claim_press(from_seat);
        self.seats[to] = Some(seat);
        self.tentative[to] = true;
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
        self.claim_press[a] = None;
        self.claim_press[b] = None;
        self.tentative[a] = false;
        self.tentative[b] = false;
        if self.pins.len() < n && self.pins.iter().any(Option::is_some) {
            self.pins.resize(n, None);
        }
        if a < self.pins.len() && b < self.pins.len() {
            self.pins.swap(a, b);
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
        let hid = self.hid.lock().unwrap();
        self.seats
            .iter()
            .map(|s| {
                let s = s.as_ref()?;
                let k = self.known.iter().find(|k| k.id.same(s))?;
                let here = match s {
                    Seat::XInput(slot) => self.connected.get(*slot as usize).copied().unwrap_or(false),
                    Seat::Wgi(id) => self.wgi_snap.iter().any(|w| w.id == *id),
                    Seat::Device { .. } => hid.iter().any(|h| h.alive.load(Ordering::Relaxed) && device_seat(h, &hid).same(s)),
                };
                Some(SeatInfo { style: k.style, name: k.name.clone(), here })
            })
            .collect()
    }

    /// Canonical `DevicePin::to_token()` for whatever controller currently holds `flat_seat`.
    pub fn seat_pin_token(&self, flat_seat: usize) -> Option<String> {
        let s = self.seats.get(flat_seat)?.as_ref()?;
        let pin = match s {
            Seat::XInput(slot) => DevicePin::XInput(*slot),
            Seat::Wgi(id) => DevicePin::Wgi(*id),
            Seat::Device { .. } => {
                let hid = self.hid.lock().unwrap();
                let h = hid.iter().find(|h| h.alive.load(Ordering::Relaxed) && device_seat(h, &hid).same(s))?;
                DevicePin::Hid(hid_pin_key(h, &hid))
            }
        };
        Some(pin.to_token())
    }

    /// Product name for XInput slot `slot`: prefers the exact paired `&IG_` HID device's
    /// product string (`x_hid_keys[slot]`) so two controllers sharing VID/PID (such as
    /// Xbox 360 and third-party XInput pads using `045e:028e`) keep their own names.
    #[cfg(windows)]
    fn xinput_slot_product(&self, slot: u32) -> String {
        let key = self.x_hid_keys.get(slot as usize).copied().unwrap_or(0);
        if key != 0
            && let Some(p) = self.x_ig.lock().unwrap().iter().find(|h| h.inst_key == key && !h.product.is_empty()).map(|h| h.product.clone())
        {
            return p;
        }
        xinput_ids(slot).and_then(|(vid, pid)| xinput_product(vid, pid)).unwrap_or_default()
    }

    /// Seat `k`'s controller's name for its player ("XBOX 360 For Windows"): the
    /// device's product name, else one for its kind (`friendly_name_for`). Asked once per
    /// seating: an XInput controller's means a look through the HID devices.
    pub fn product_name(&self, k: usize) -> Option<String> {
        let s = self.seats.get(k)?.as_ref()?;
        let style = self.known.iter().find(|c| c.id.same(s)).map_or(Style::Xbox, |c| c.style);
        let (product, kind) = match s {
            #[cfg(windows)]
            Seat::XInput(slot) => (self.xinput_slot_product(*slot), DeviceKind::Gamepad),
            #[cfg(not(windows))]
            Seat::XInput(_) => (String::new(), DeviceKind::Gamepad),
            Seat::Wgi(id) => (self.wgi_snap.iter().find(|w| w.id == *id).map(|w| w.product.clone()).unwrap_or_default(), DeviceKind::Gamepad),
            Seat::Device { .. } => {
                let hid = self.hid.lock().unwrap();
                hid.iter()
                    .find(|h| device_seat(h, &hid).same(s))
                    .map(|h| (h.product.clone(), h.kind))
                    .unwrap_or_else(|| (String::new(), DeviceKind::Gamepad))
            }
        };
        Some(friendly_name_for(&product, style, kind))
    }

    /// A seat's controller's name for the log.
    fn name_of(&self, s: Option<&Seat>) -> String {
        s.and_then(|s| self.known.iter().find(|k| k.id.same(s))).map_or_else(|| "a controller".to_string(), |k| k.name.clone())
    }

    /// Every pad's buttons together, the stick folded into the d-pad.
    pub fn poll(&mut self) -> u32 {
        self.polls += 1;
        self.homes.clear();
        self.newly_seated.clear();
        self.newly_confirmed.clear();
        if self.last_scan.is_none_or(|t| t.elapsed() > Duration::from_secs(3)) && self.scan.as_ref().is_none_or(|t| t.is_finished()) {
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
            hid.retain(|h| h.alive.load(Ordering::Relaxed));
            let meta: Vec<(Seat, u64)> = hid.iter().map(|h| (device_seat(h, &hid), hid_pin_key(h, &hid))).collect();
            for (h, (id, pin_key)) in hid.iter_mut().zip(meta) {
                let s = *h.state.lock().unwrap();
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
        for l in &live {
            let b = l.state.buttons | l.dir;
            all |= b;
            if l.state.buttons != 0 && l.state.buttons != self.last_buttons {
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
        self.last_buttons = all;
        all
    }

    /// Reads one XInput slot (`0..3`), updating cached slot state and appending to `live`.
    fn poll_xinput_slot(&mut self, get: GetStateFn, pad: u32, live: &mut Vec<Live>) {
        let i = pad as usize;
        let mut s = [0u8; STATE_LEN];
        let ok = unsafe { get(pad, &mut s) } == 0;
        self.connected[i] = ok;
        if !ok {
            self.tried[i] = Some(Instant::now());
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
    fn correlate_xinput_hid(&mut self) {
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

    /// The seat controller `id` holds.
    fn seat_of(&self, id: &Seat) -> Option<usize> {
        self.seats.iter().position(|s| s.as_ref().is_some_and(|s| s.same(id)))
    }

    /// The seat a controller used for the first time takes: the first open one free, then
    /// the first open one whose controller is away, `Yes` ones before `Later` ones. Pinned
    /// seats are reserved for their pinned device while unpinned seats are available; if
    /// all unpinned seats are taken and a pinned seat's device is offline, an unseated
    /// controller of the same kind can claim it so a shifted wireless slot never bricks
    /// the session.
    fn free_seat(&mut self, live: &[Live], pin: DevicePin) -> Option<usize> {
        let away = |s: &Option<Seat>| s.as_ref().is_some_and(|s| !live.iter().any(|l| l.id.same(s)));
        let pinned = |k: usize| self.pins.get(k).is_some_and(Option::is_some);
        if self.open.is_empty() {
            if let Some(k) = self.seats.iter().enumerate().position(|(k, s)| s.is_none() && !pinned(k)) {
                return Some(k);
            }
            self.seats.push(None);
            self.claim_press.push(None);
            self.tentative.push(false);
            return Some(self.seats.len() - 1);
        }
        for want in [Open::Yes, Open::Later] {
            let open = |k: usize| self.open.get(k) == Some(&want) && !pinned(k);
            if let Some(k) = (0..self.seats.len()).find(|&k| open(k) && self.seats[k].is_none()) {
                return Some(k);
            }
            if let Some(k) = (0..self.seats.len()).find(|&k| open(k) && away(&self.seats[k])) {
                return Some(k);
            }
        }
        let same_kind = |a: DevicePin, b: DevicePin| {
            matches!(
                (a, b),
                (DevicePin::XInput(_), DevicePin::XInput(_)) | (DevicePin::Wgi(_), DevicePin::Wgi(_)) | (DevicePin::Hid(_), DevicePin::Hid(_))
            )
        };
        for k in 0..self.seats.len() {
            if self.open.get(k) == Some(&Open::No) {
                continue;
            }
            let Some(seat_pin) = self.pins.get(k).copied().flatten() else { continue };
            let pin_online = live.iter().any(|l| l.pin == seat_pin);
            if !pin_online && same_kind(pin, seat_pin) && (self.seats[k].is_none() || away(&self.seats[k])) {
                self.notes.push(format!("input: pinned device {} for seat {k} is offline; allowing {} to claim it", seat_pin.to_token(), pin.to_token()));
                return Some(k);
            }
        }
        None
    }

    /// Whether `pin` is reserved for a currently open seat (`self.open[k] != Open::No`).
    /// Pins on closed or exited seats do not block a controller from claiming another
    /// player's open seat or an offline-pinned seat.
    fn pinned_to_open_seat(&self, pin: DevicePin) -> bool {
        self.pins.iter().enumerate().any(|(k, p)| *p == Some(pin) && self.open.get(k) != Some(&Open::No))
    }

    /// Seats pinned controllers immediately, pre-seats unambiguous explicit `Controller`
    /// seats and `Auto` seats (`0 < M <= N` gamepads, tentative when `M < N`) at boot,
    /// seats remaining controllers when first used, and keeps track of twins.
    fn place(&mut self, live: &[Live]) {
        self.last_live_count = live.len();
        self.tentative.resize(self.seats.len(), false);
        // Known ones follow their device to its path now.
        for l in live {
            match self.known.iter_mut().find(|k| k.id.same(&l.id)) {
                Some(k) => k.id = l.id.clone(),
                None => self.known.push(Known { id: l.id.clone(), name: l.name.clone(), style: l.style, used: false, buttons: 0, active_at: 0, twin_of: None, disagrees: 0 }),
            }
        }
        for s in self.seats.iter_mut().flatten() {
            if let Some(l) = live.iter().find(|l| l.id.same(s)) {
                *s = l.id.clone();
            }
        }
        // 1. Pinned devices bind immediately as soon as they are connected (no button press needed).
        for seat_idx in 0..self.pins.len() {
            let Some(pin) = self.pins[seat_idx] else { continue };
            if self.open.get(seat_idx) == Some(&Open::No) {
                continue;
            }
            let Some(l) = live.iter().find(|l| l.pin == pin) else { continue };
            if self.seats.len() <= seat_idx {
                self.seats.resize(seat_idx + 1, None);
            }
            self.claim_press.resize(self.seats.len(), None);
            self.tentative.resize(self.seats.len(), false);
            let already = self.seats[seat_idx].as_ref().is_some_and(|s| s.same(&l.id));
            if !already {
                if let Some(other) = self.seat_of(&l.id) {
                    self.seats[other] = None;
                    self.tentative[other] = false;
                    self.clear_claim_press(other);
                }
                self.seats[seat_idx] = Some(l.id.clone());
                self.tentative[seat_idx] = false;
                self.clear_claim_press(seat_idx);
                self.newly_seated.push((seat_idx, l.name.clone()));
            }
        }
        // 2. Unambiguous boot pre-seating once initial device scan finishes:
        //    (a) Explicit `Controller` seats: whenever unseated live devices <= empty explicit seats.
        //    (b) `Auto` (`Open::Yes`) seats: whenever 0 < unseated live gamepads <= empty open seats
        //        (filtering to `DeviceKind::Gamepad` and skipping ambiguous XInput+HID twin
        //        pairs). When fewer gamepads than seats exist (`M < N`), seats are marked
        //        `tentative` so typing on KB/M first migrates the untouched pad to the next
        //        open seat without a misleading boot toast.
        if !self.open.is_empty() && self.scanned() {
            let empty_explicit: Vec<usize> = (0..self.seats.len())
                .filter(|&k| {
                    self.explicit_pads.get(k) == Some(&true)
                        && self.open.get(k) == Some(&Open::Yes)
                        && self.pins.get(k).is_none_or(Option::is_none)
                        && self.seats[k].is_none()
                })
                .collect();
            if !empty_explicit.is_empty() {
                let unseated: Vec<&Live> = live
                    .iter()
                    .filter(|l| {
                        self.seat_of(&l.id).is_none()
                            && !self.pinned_to_open_seat(l.pin)
                            && !self.known.iter().any(|k| k.id.same(&l.id) && k.twin_of.is_some())
                    })
                    .collect();
                if !unseated.is_empty() && unseated.len() <= empty_explicit.len() {
                    let count = unseated.len();
                    for (seat_idx, l) in empty_explicit.into_iter().zip(unseated) {
                        self.seats[seat_idx] = Some(l.id.clone());
                        self.tentative[seat_idx] = false;
                        self.clear_claim_press(seat_idx);
                        self.newly_seated.push((seat_idx, l.name.clone()));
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
                        && self.seats[k].is_none()
                })
                .collect();
            if !empty_auto.is_empty() {
                let unseated: Vec<&Live> = live
                    .iter()
                    .filter(|l| {
                        l.kind == DeviceKind::Gamepad
                            && self.seat_of(&l.id).is_none()
                            && !self.pinned_to_open_seat(l.pin)
                            && !self.known.iter().any(|k| k.id.same(&l.id) && k.twin_of.is_some())
                    })
                    .collect();
                let has_xinput = unseated.iter().any(|l| matches!(l.id, Seat::XInput(_) | Seat::Wgi(_)));
                let has_non_xbox_hid = unseated.iter().any(|l| matches!(l.id, Seat::Device { .. }) && l.style != Style::Xbox);
                let ambiguous_twin_pair = has_xinput && has_non_xbox_hid;
                if !unseated.is_empty() && unseated.len() <= empty_auto.len() && !ambiguous_twin_pair {
                    let count = unseated.len();
                    let empty_len = empty_auto.len();
                    let is_tentative = count < empty_len;
                    for (seat_idx, l) in empty_auto.into_iter().zip(unseated) {
                        self.seats[seat_idx] = Some(l.id.clone());
                        self.tentative[seat_idx] = is_tentative;
                        self.clear_claim_press(seat_idx);
                        if !is_tentative {
                            self.newly_seated.push((seat_idx, l.name.clone()));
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
        let known = |me: &Pads, id: &Seat| me.known.iter().position(|k| k.id.same(id)).expect("every live controller is known");
        for l in live {
            let i = known(self, &l.id);
            let fresh_button = l.state.buttons & !self.known[i].buttons != 0;
            if let Some(of) = self.known[i].twin_of.clone() {
                self.twin(i, l, &of, live);
            } else if ((l.state.in_use() && !self.known[i].used) || fresh_button) && self.seat_of(&l.id).is_none() && !self.pinned_to_open_seat(l.pin) {
                self.first_use(i, l, live);
            } else if l.state.in_use()
                && let Some(seat_idx) = self.seat_of(&l.id)
                && self.tentative.get(seat_idx) == Some(&true)
            {
                self.tentative[seat_idx] = false;
                self.newly_confirmed.push((seat_idx, l.name.clone()));
                self.notes.push(format!("input: {} confirmed tentative seat {seat_idx} on first input", l.name));
            }
            let k = &mut self.known[i];
            k.used = l.state.in_use();
            k.buttons = l.state.buttons;
        }
    }

    /// Controller `known[i]` (`l`) started being used and holds no seat: it's another
    /// controller's twin, or it takes a seat if one is open.
    fn first_use(&mut self, i: usize, l: &Live, live: &[Live]) {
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
                && self.known.iter().any(|k| k.id.same(&o.id) && k.twin_of.is_none() && k.active_at + 1 >= polls)
        });
        if let Some(o) = partner {
            self.known[i].twin_of = Some(o.id.clone());
            self.known[i].disagrees = 0;
            self.notes.push(format!(
                "input: {} went down with {} (matching input at the same moment): one pad seen twice (a controller app's virtual pad beside the real one), so it takes no seat of its own",
                l.name, o.name
            ));
            return;
        }
        let Some(k) = self.free_seat(live, l.pin) else {
            if !self.open.is_empty() {
                self.notes.push(format!("input: {} was used, but no player's seat is open for a controller: it works the focused player's overlay only", l.name));
            }
            return;
        };
        if let Some(old) = self.seats[k].take() {
            let name = self.name_of(Some(&old));
            self.notes.push(format!("input: seat {k}'s controller ({name}) is away, so {} takes it", l.name));
        }
        self.seats[k] = Some(l.id.clone());
        if self.claim_press.len() <= k {
            self.claim_press.resize(k + 1, None);
        }
        if self.tentative.len() <= k {
            self.tentative.resize(k + 1, false);
        }
        self.tentative[k] = false;
        self.claim_press[k] = (l.state.buttons != 0).then(Instant::now);
        self.newly_seated.push((k, l.name.clone()));
    }

    /// Twin `known[i]` (`l`) of controller `of`: it takes `of`'s seat when `of` goes
    /// (the remapper closed), and is a controller of its own again once it has
    /// disagreed with `of` for a while.
    fn twin(&mut self, i: usize, l: &Live, of: &Seat, live: &[Live]) {
        let Some(o) = live.iter().find(|o| o.id.same(of)) else {
            self.known[i].twin_of = None;
            if let Some(k) = self.seat_of(of) {
                self.seats[k] = Some(l.id.clone());
                self.clear_claim_press(k);
                self.notes.push(format!("input: {} went away; {}, the same pad seen twice, keeps its seat {k}", self.name_of(Some(of)), l.name));
            }
            return;
        };
        let k = &mut self.known[i];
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

#[cfg(windows)]
fn clear_claim_press_for_slot(seats: &[Option<Seat>], claim_press: &mut [Option<Instant>], slot: u32) {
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
fn hid_pin_key(h: &Hid, all: &[Hid]) -> u64 {
    let k = h.key(all);
    if k != 0 {
        return k;
    }
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in format!("hid-path:{:04x}:{:04x}:{}", h.vid, h.pid, h.path).bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash.max(1)
}

/// A HID (evdev) device's seat: its path, and its serial's key unless another device
/// that's there has the same one (identical pads with one serial number).
fn device_seat(h: &Hid, all: &[Hid]) -> Seat {
    let shared = all.iter().any(|o| !Arc::ptr_eq(&o.alive, &h.alive) && o.alive.load(Ordering::Relaxed) && o.serial_key == h.serial_key);
    Seat::Device { path: h.path.clone(), serial: if shared { 0 } else { h.serial_key } }
}

impl Drop for Pads {
    /// Stops the scan and the readers, and waits for them.
    fn drop(&mut self) {
        self.threads.stop.store(true, Ordering::Release);
        if let Some(t) = self.scan.take() {
            let _ = t.join();
        }
        self.threads.stop_all(STOP_WAIT);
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
                        hid_key: h.key(&hid),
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
fn unique_keys(readings: &mut [Option<Reading>]) {
    let keys: Vec<u64> = readings.iter().flatten().map(|r| r.hid_key).collect();
    for r in readings.iter_mut().flatten() {
        if r.hid_key != 0 && keys.iter().filter(|k| **k == r.hid_key).count() > 1 {
            r.hid_key = 0;
        }
    }
}

/// The buttons in `b`, by name.
pub fn names(b: u32) -> String {
    let all = [
        (SOUTH, "A/Cross"),
        (EAST, "B/Circle"),
        (WEST, "X/Square"),
        (NORTH, "Y/Triangle"),
        (LB, "LB"),
        (RB, "RB"),
        (BACK, "View/Create"),
        (START, "Menu/Options"),
        (HOME, "Home/Guide/PS"),
        (LSTICK, "L3"),
        (RSTICK, "R3"),
        (UP, "Up"),
        (DOWN, "Down"),
        (LEFT, "Left"),
        (RIGHT, "Right"),
    ];
    let v: Vec<&str> = all.iter().filter(|(x, _)| b & x != 0).map(|(_, n)| *n).collect();
    if v.is_empty() { "-".into() } else { v.join(" + ") }
}

/// XInput is Windows' alone.
#[cfg(not(windows))]
fn xinput() -> Option<GetStateFn> {
    None
}

#[cfg(windows)]
fn xinput() -> Option<GetStateFn> {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
    for dll in ["xinput1_4.dll", "xinput1_3.dll"] {
        let wide: Vec<u16> = dll.encode_utf16().chain(Some(0)).collect();
        // From System32 and nowhere else (see `only_system_dlls` in main.rs).
        let m = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if m.is_null() {
            continue;
        }
        let f = unsafe { GetProcAddress(m, 100 as *const u8) }
            .or_else(|| unsafe { GetProcAddress(m, c"XInputGetState".as_ptr().cast()) });
        if let Some(f) = f {
            return Some(unsafe { std::mem::transmute::<_, GetStateFn>(f) });
        }
    }
    None
}

fn from_xinput(s: &[u8; STATE_LEN]) -> State {
    let w = u16::from_le_bytes([s[4], s[5]]);
    let map = [
        (0x0001, UP),
        (0x0002, DOWN),
        (0x0004, LEFT),
        (0x0008, RIGHT),
        (0x0010, START),
        (0x0020, BACK),
        (0x0040, LSTICK),
        (0x0080, RSTICK),
        (0x0100, LB),
        (0x0200, RB),
        (0x0400, HOME),
        (0x1000, SOUTH),
        (0x2000, EAST),
        (0x4000, WEST),
        (0x8000, NORTH),
    ];
    let buttons = map.iter().filter(|(x, _)| w & x != 0).fold(0, |b, (_, l)| b | l);
    let thumb = |at: usize| (i16::from_le_bytes([s[at], s[at + 1]]) as f32 / 32767.0).max(-1.0);
    let trigger = |v: u8| f32::from(v) / 255.0;
    State { buttons, lx: thumb(8), ly: thumb(10), rx: thumb(12), ry: thumb(14), lt: trigger(s[6]), rt: trigger(s[7]) }
}

/// A d-pad hat value (0 = up, clockwise, 8 or more = centred).
#[cfg(any(windows, test))]
fn hat(v: u8) -> u32 {
    match v {
        0 => UP,
        1 => UP | RIGHT,
        2 => RIGHT,
        3 => RIGHT | DOWN,
        4 => DOWN,
        5 => DOWN | LEFT,
        6 => LEFT,
        7 => LEFT | UP,
        _ => 0,
    }
}

#[cfg(any(windows, test))]
fn axis(v: u8) -> f32 {
    ((v as f32 - 128.0) / 127.0).max(-1.0)
}

/// An 8-bit trigger, 0..1.
#[cfg(any(windows, test))]
fn trigger(v: u8) -> f32 {
    f32::from(v) / 255.0
}

/// A digital trigger (the Switch Pro's ZL / ZR): released or all the way.
#[cfg(any(windows, test))]
fn pulled(down: bool) -> f32 {
    if down { 1.0 } else { 0.0 }
}

/// A value's logical range from a generic pad's report descriptor, and its size in bits.
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq)]
struct Range {
    min: i32,
    max: i32,
    bits: u16,
}

#[cfg(any(windows, test))]
impl Range {
    fn new(min: i32, max: i32, bits: u16) -> Range {
        // A maximum written in too few bytes (65535 as two) comes back negative: it
        // means the field's unsigned top.
        let max = if max < min && min >= 0 && (1..32).contains(&bits) { ((1i64 << bits) - 1) as i32 } else { max };
        Range { min, max, bits }
    }

    /// The raw field as the number the descriptor means: a range below zero is
    /// two's complement in `bits`.
    fn signed(self, v: u32) -> i64 {
        if self.min < 0 && self.bits == 32 {
            i64::from(v as i32)
        } else if self.min < 0 && (1..32).contains(&self.bits) && (v >> (self.bits - 1)) & 1 == 1 {
            v as i64 - (1i64 << self.bits)
        } else {
            v as i64
        }
    }
}

/// A generic pad's stick and hat ranges, read once when it's opened.
#[cfg(windows)]
#[derive(Clone, Copy, Debug, Default)]
struct Ranges {
    x: Option<Range>,
    y: Option<Range>,
    /// Z / Rz: the right stick on most DirectInput pads.
    z: Option<Range>,
    rz: Option<Range>,
    /// Rx / Ry: the right stick on pads without Z / Rz.
    rx: Option<Range>,
    ry: Option<Range>,
    hat: Option<Range>,
    /// Simulation Controls: Steering, Throttle, Brake, Accelerator, Clutch.
    steering: Option<Range>,
    throttle: Option<Range>,
    brake: Option<Range>,
    accel: Option<Range>,
    clutch: Option<Range>,
}

/// A stick value as -1..1 across its range. Without one (a descriptor Windows
/// couldn't read), a guess: 8 or 16 bits, unsigned.
#[cfg(any(windows, test))]
fn stick(v: u32, r: Option<Range>) -> f32 {
    match r {
        Some(r) if r.max > r.min => {
            let v = r.signed(v).clamp(r.min as i64, r.max as i64) as f64;
            let half = (r.max as f64 - r.min as f64) / 2.0;
            ((v - r.min as f64 - half) / half) as f32
        }
        _ if v <= 255 => axis(v as u8),
        _ => ((v as f32 - 32768.0) / 32767.0).clamp(-1.0, 1.0),
    }
}

/// The d-pad from a hat value: positions count from the range's minimum (some pads
/// start at 1), 4 of them on a 4-way hat. Outside the range is the null value pads send
/// for released, not a direction.
#[cfg(any(windows, test))]
fn hat_in(v: u32, r: Option<Range>) -> u32 {
    let Some(r) = r else { return hat(v.min(255) as u8) };
    let v = r.signed(v);
    let span = i64::from(r.max) - i64::from(r.min);
    if v < i64::from(r.min) || v > i64::from(r.max) || span > 8 {
        return 0;
    }
    let pos = (v - i64::from(r.min)) as u8;
    if span == 3 { hat(pos * 2) } else { hat(pos) }
}

/// The logical range of usage `page`:`usage` in a pad's input reports.
#[cfg(windows)]
fn value_range(pre: isize, page: u16, usage: u16) -> Option<Range> {
    use windows_sys::Win32::Devices::HumanInterfaceDevice::{HIDP_VALUE_CAPS, HidP_GetSpecificValueCaps, HidP_Input};
    let mut caps: [HIDP_VALUE_CAPS; 4] = unsafe { std::mem::zeroed() };
    let mut n = caps.len() as u16;
    let rc = unsafe { HidP_GetSpecificValueCaps(HidP_Input, page, 0, usage, caps.as_mut_ptr(), &mut n, pre) };
    (rc == 0x0011_0000 && n >= 1).then(|| Range::new(caps[0].LogicalMin, caps[0].LogicalMax, caps[0].BitSize))
}

/// DualShock 4 / DualSense in their common layout: sticks at 0..4, buttons from `b`,
/// the triggers' travel at `t` and `t + 1`.
#[cfg(any(windows, test))]
fn playstation(r: &[u8], b: usize, t: usize) -> Option<State> {
    if r.len() < (b + 3).max(t + 2) {
        return None;
    }
    let (b0, b1, b2) = (r[b], r[b + 1], r[b + 2]);
    let mut buttons = hat(b0 & 0x0f);
    let face = [(0x10, WEST), (0x20, SOUTH), (0x40, EAST), (0x80, NORTH)];
    buttons |= face.iter().filter(|(x, _)| b0 & x != 0).fold(0, |a, (_, l)| a | l);
    let more = [(0x01, LB), (0x02, RB), (0x10, BACK), (0x20, START), (0x40, LSTICK), (0x80, RSTICK)];
    buttons |= more.iter().filter(|(x, _)| b1 & x != 0).fold(0, |a, (_, l)| a | l);
    if b2 & 0x01 != 0 {
        buttons |= HOME;
    }
    Some(State { buttons, lx: axis(r[0]), ly: -axis(r[1]), rx: axis(r[2]), ry: -axis(r[3]), lt: trigger(r[t]), rt: trigger(r[t + 1]) })
}

/// Parses one input report from a known pad. `report` starts with the report id.
#[cfg(any(windows, test))]
fn parse_known(vid: u16, pid: u16, report: &[u8]) -> Option<State> {
    let (id, r) = report.split_first()?;
    match (vid, pid) {
        // DualShock 4 (v1, v2, wireless adapter).
        (0x054c, 0x05c4 | 0x09cc | 0x0ba0) => match id {
            // Triggers right after the buttons.
            0x01 => playstation(r, 4, 7),
            0x11 if r.len() > 6 => playstation(&r[2..], 4, 7),
            _ => None,
        },
        // DualSense, DualSense Edge.
        (0x054c, 0x0ce6 | 0x0df2) => match id {
            // The full report: triggers right after the sticks.
            0x01 if r.len() >= 10 && r.len() > 30 => playstation(r, 7, 4),
            // Bluetooth's simple report is laid out as the DualShock 4's.
            0x01 => playstation(r, 4, 7),
            0x31 if r.len() > 11 => playstation(&r[1..], 7, 4),
            _ => None,
        },
        // Switch Pro Controller.
        (0x057e, 0x2009) => match id {
            0x3f if r.len() >= 3 => {
                let (b0, b1) = (r[0], r[1]);
                let mut buttons = hat(r[2]);
                // Nintendo's positions: B south, A east, Y west, X north.
                let map0 = [(0x01, SOUTH), (0x02, EAST), (0x04, WEST), (0x08, NORTH), (0x10, LB), (0x20, RB)];
                buttons |= map0.iter().filter(|(x, _)| b0 & x != 0).fold(0, |a, (_, l)| a | l);
                let map1 = [(0x01, BACK), (0x02, START), (0x04, LSTICK), (0x08, RSTICK), (0x10, HOME)];
                buttons |= map1.iter().filter(|(x, _)| b1 & x != 0).fold(0, |a, (_, l)| a | l);
                // The sticks after the hat: four 16-bit values, centred on 0x8000, down
                // positive.
                let at = |i: usize| ((f32::from(u16::from_le_bytes([r[i], r[i + 1]])) - 32768.0) / 32767.0).clamp(-1.0, 1.0);
                let (lx, ly, rx, ry) = if r.len() >= 11 { (at(3), -at(5), at(7), -at(9)) } else { (0.0, 0.0, 0.0, 0.0) };
                Some(State { buttons, lx, ly, rx, ry, lt: pulled(b0 & 0x40 != 0), rt: pulled(b0 & 0x80 != 0) })
            }
            0x30 if r.len() >= 11 => {
                let (right, shared, left) = (r[2], r[3], r[4]);
                let map = [
                    (right, 0x01, WEST),
                    (right, 0x02, NORTH),
                    (right, 0x04, SOUTH),
                    (right, 0x08, EAST),
                    (right, 0x40, RB),
                    (shared, 0x01, BACK),
                    (shared, 0x02, START),
                    (shared, 0x04, RSTICK),
                    (shared, 0x08, LSTICK),
                    (shared, 0x10, HOME),
                    (left, 0x01, DOWN),
                    (left, 0x02, UP),
                    (left, 0x04, RIGHT),
                    (left, 0x08, LEFT),
                    (left, 0x40, LB),
                ];
                let buttons = map.iter().filter(|(v, x, _)| v & x != 0).fold(0, |a, (_, _, l)| a | l);
                // Each stick: two 12-bit values packed in three bytes, up positive.
                let stick_at = |at: usize| {
                    let raw_x = u16::from(r[at]) | (u16::from(r[at + 1] & 0x0f) << 8);
                    let raw_y = u16::from(r[at + 1] >> 4) | (u16::from(r[at + 2]) << 4);
                    let unit = |v: u16| ((v as f32 - 2048.0) / 1400.0).clamp(-1.0, 1.0);
                    (unit(raw_x), unit(raw_y))
                };
                let (lx, ly) = stick_at(5);
                let (rx, ry) = stick_at(8);
                Some(State { buttons, lx, ly, rx, ry, lt: pulled(left & 0x80 != 0), rt: pulled(right & 0x80 != 0) })
            }
            _ => None,
        },
        _ => None,
    }
}

/// Classifies a HID controller by its top-level usage, simulation axes, and product name.
#[cfg(any(windows, test))]
fn classify_kind(usage_page: u16, usage: u16, product: &str, has_steering: bool, has_throttle: bool) -> DeviceKind {
    if usage_page == 0x02 {
        return match usage {
            0x02 => DeviceKind::Wheel,
            0x01 | 0x05 => DeviceKind::FlightStick,
            _ => DeviceKind::Joystick,
        };
    }
    let lower = product.to_ascii_lowercase();
    if has_steering
        || ["wheel", "driving", "racing", "pedals", "g29", "g920", "g923", "t300", "t150", "t248", "fanatec", "moza", "simagic"]
            .iter()
            .any(|k| lower.contains(k))
    {
        return DeviceKind::Wheel;
    }
    if ["flight", "hotas", "throttle", "yoke", "rudder", "t.16000", "warthog", "virpil", "vkb", "x52", "x56"]
        .iter()
        .any(|k| lower.contains(k))
    {
        return DeviceKind::FlightStick;
    }
    if has_throttle || (usage == 0x04 && (lower.contains("joystick") || lower.contains("stick"))) {
        return DeviceKind::Joystick;
    }
    DeviceKind::Gamepad
}

/// Whether a HID top-level collection is a game controller, racing wheel, or flight stick.
#[cfg(any(windows, test))]
fn is_supported_hid_usage(usage_page: u16, usage: u16) -> bool {
    match usage_page {
        // Generic Desktop: Joystick (4), Gamepad (5), Multi-axis Controller (8).
        0x01 => matches!(usage, 0x04 | 0x05 | 0x08),
        // Simulation Controls: Flight (1), Automobile/Wheel (2), Sailing (4), Spaceship (5).
        0x02 => matches!(usage, 0x01 | 0x02 | 0x04 | 0x05),
        _ => false,
    }
}

/// The glyphs for a pad by its USB vendor.
pub(crate) fn style_of(vid: u16) -> Style {
    match vid {
        0x054c => Style::PlayStation,
        0x057e => Style::Nintendo,
        _ => Style::Xbox,
    }
}

/// Linux's controllers are its evdev devices.
#[cfg(unix)]
fn scan_hid(list: &Arc<Mutex<Vec<Hid>>>, threads: &Arc<Threads>) {
    crate::backend::linux::pads::scan(list, threads);
}

#[cfg(windows)]
fn scan_hid(list: &Arc<Mutex<Vec<Hid>>>, x_ig: &Arc<Mutex<Vec<IgHid>>>, threads: &Arc<Threads>) {
    for path in hid_paths() {
        if threads.stopping() {
            return;
        }
        if path.to_ascii_lowercase().contains("ig_") {
            if !x_ig.lock().unwrap().iter().any(|h| h.path == path && h.alive.load(Ordering::Relaxed)) {
                open_ig_hid(x_ig, threads, path);
            }
            continue;
        }
        if list.lock().unwrap().iter().any(|h| h.path == path) {
            continue;
        }
        open_hid(list, threads, path);
    }
}

/// Extracts the two-digit `&IG_XX` index from an XInput HID interface path (`0..4`).
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
fn ig_index_in_path(path: &str) -> Option<u8> {
    let lower = path.to_ascii_lowercase();
    let at = lower.find("&ig_")? + 4;
    let digits = lower.get(at..at + 2)?;
    u8::from_str_radix(digits, 16).ok().filter(|&n| n < 4)
}

/// Opens an XInput controller's `&IG_` HID interface purely for slot-to-HID correlation
/// (`correlate_xinput_hid`), never as a standalone `Seat::Device`.
#[cfg(windows)]
fn open_ig_hid(list: &Arc<Mutex<Vec<IgHid>>>, threads: &Arc<Threads>, path: String) {
    use windows_sys::Win32::Devices::HumanInterfaceDevice::{
        HIDD_ATTRIBUTES, HIDP_CAPS, HidD_FreePreparsedData, HidD_GetAttributes, HidD_GetPreparsedData, HidP_GetCaps,
    };
    use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_READ, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
    let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
    let (h, readable) = {
        let rw = unsafe { CreateFileW(wide.as_ptr(), GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE, std::ptr::null(), OPEN_EXISTING, 0, std::ptr::null_mut()) };
        if rw != INVALID_HANDLE_VALUE {
            (rw, true)
        } else {
            let ro = unsafe { CreateFileW(wide.as_ptr(), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, std::ptr::null(), OPEN_EXISTING, 0, std::ptr::null_mut()) };
            if ro == INVALID_HANDLE_VALUE {
                return;
            }
            (ro, false)
        }
    };
    let mut attr: HIDD_ATTRIBUTES = unsafe { std::mem::zeroed() };
    attr.Size = size_of::<HIDD_ATTRIBUTES>() as u32;
    let mut pre = 0isize;
    if !unsafe { HidD_GetAttributes(h, &mut attr) } || !unsafe { HidD_GetPreparsedData(h, &mut pre) } {
        unsafe { CloseHandle(h) };
        return;
    }
    let mut caps: HIDP_CAPS = unsafe { std::mem::zeroed() };
    unsafe { HidP_GetCaps(pre, &mut caps) };
    if !is_supported_hid_usage(caps.UsagePage, caps.Usage) || caps.InputReportByteLength == 0 {
        unsafe { HidD_FreePreparsedData(pre) };
        unsafe { CloseHandle(h) };
        return;
    }
    let inst_key = peerparty_protocol::input_shm::hid_instance_key(attr.VendorID, attr.ProductID, &path).unwrap_or(0);
    if inst_key == 0 {
        unsafe { HidD_FreePreparsedData(pre) };
        unsafe { CloseHandle(h) };
        return;
    }
    let ig_index = ig_index_in_path(&path);
    let product = product_of(h);
    let state = Arc::new(Mutex::new(State::default()));
    let alive = Arc::new(AtomicBool::new(true));
    if !readable {
        unsafe { HidD_FreePreparsedData(pre) };
        unsafe { CloseHandle(h) };
        list.lock().unwrap().push(IgHid { path, vid: attr.VendorID, pid: attr.ProductID, product, ig_index, inst_key, state, alive });
        return;
    }
    let ranges = Ranges {
        x: value_range(pre, 0x01, 0x30),
        y: value_range(pre, 0x01, 0x31),
        z: value_range(pre, 0x01, 0x32),
        rz: value_range(pre, 0x01, 0x35),
        rx: value_range(pre, 0x01, 0x33),
        ry: value_range(pre, 0x01, 0x34),
        hat: value_range(pre, 0x01, 0x39),
        steering: None,
        throttle: None,
        brake: None,
        accel: None,
        clutch: None,
    };
    let len = caps.InputReportByteLength as usize;
    let (h_raw, stop, reader_alive, reader_state) = (h as usize, threads.clone(), alive.clone(), state.clone());
    list.lock().unwrap().push(IgHid { path, vid: attr.VendorID, pid: attr.ProductID, product, ig_index, inst_key, state, alive: alive.clone() });
    let read = move || {
        let mut buf = vec![0u8; len.max(64)];
        while !stop.stopping() {
            let mut got = 0u32;
            let ok = unsafe { windows_sys::Win32::Storage::FileSystem::ReadFile(h_raw as _, buf.as_mut_ptr(), len as u32, &mut got, std::ptr::null_mut()) };
            if ok == 0 || got == 0 {
                break;
            }
            if let Some(s) = parse_generic(pre, ranges, &buf[..got as usize]) {
                *reader_state.lock().unwrap() = s;
            }
        }
        reader_alive.store(false, Ordering::Relaxed);
        unsafe { HidD_FreePreparsedData(pre) };
        unsafe { CloseHandle(h_raw as _) };
    };
    if !threads.spawn("peerparty-ig-hid", read) {
        list.lock().unwrap().retain(|e| !Arc::ptr_eq(&e.alive, &alive));
        unsafe { HidD_FreePreparsedData(pre) };
        unsafe { CloseHandle(h) };
    }
}

/// Every HID device's path.
#[cfg(windows)]
fn hid_paths() -> Vec<String> {
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
        DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
        SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
    };
    use windows_sys::Win32::Devices::HumanInterfaceDevice::HidD_GetHidGuid;
    let mut guid = unsafe { std::mem::zeroed() };
    unsafe { HidD_GetHidGuid(&mut guid) };
    let set = unsafe { SetupDiGetClassDevsW(&guid, std::ptr::null(), std::ptr::null_mut(), DIGCF_PRESENT | DIGCF_DEVICEINTERFACE) };
    if set as isize == -1 {
        return Vec::new();
    }
    let mut paths = Vec::new();
    for i in 0.. {
        let mut iface: SP_DEVICE_INTERFACE_DATA = unsafe { std::mem::zeroed() };
        iface.cbSize = size_of::<SP_DEVICE_INTERFACE_DATA>() as u32;
        if unsafe { SetupDiEnumDeviceInterfaces(set, std::ptr::null(), &guid, i, &mut iface) } == 0 {
            break;
        }
        let mut buf = vec![0u8; 1024];
        let detail = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
        unsafe { (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32 };
        if unsafe {
            SetupDiGetDeviceInterfaceDetailW(set, &iface, detail, buf.len() as u32, std::ptr::null_mut(), std::ptr::null_mut())
        } == 0
        {
            continue;
        }
        let p = unsafe { std::ptr::addr_of!((*detail).DevicePath) } as *const u16;
        let mut n = 0;
        while unsafe { *p.add(n) } != 0 && n < 500 {
            n += 1;
        }
        paths.push(String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, n) }));
    }
    unsafe { SetupDiDestroyDeviceInfoList(set) };
    paths
}

#[cfg(windows)]
fn open_hid(list: &Arc<Mutex<Vec<Hid>>>, threads: &Arc<Threads>, path: String) {
    use windows_sys::Win32::Devices::HumanInterfaceDevice::{
        HIDD_ATTRIBUTES, HIDP_CAPS, HidD_FreePreparsedData, HidD_GetAttributes, HidD_GetPreparsedData, HidP_GetCaps,
    };
    use windows_sys::Win32::Foundation::{GENERIC_READ, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
    let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
    let h = unsafe {
        CreateFileW(wide.as_ptr(), GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE, std::ptr::null(), OPEN_EXISTING, 0, std::ptr::null_mut())
    };
    if h == INVALID_HANDLE_VALUE {
        return;
    }
    let close = || unsafe { windows_sys::Win32::Foundation::CloseHandle(h) };
    let mut attr: HIDD_ATTRIBUTES = unsafe { std::mem::zeroed() };
    attr.Size = size_of::<HIDD_ATTRIBUTES>() as u32;
    let mut pre = 0isize;
    if !unsafe { HidD_GetAttributes(h, &mut attr) } || !unsafe { HidD_GetPreparsedData(h, &mut pre) } {
        close();
        return;
    }
    let mut caps: HIDP_CAPS = unsafe { std::mem::zeroed() };
    unsafe { HidP_GetCaps(pre, &mut caps) };
    if !is_supported_hid_usage(caps.UsagePage, caps.Usage) || caps.InputReportByteLength == 0 {
        unsafe { HidD_FreePreparsedData(pre) };
        close();
        return;
    }
    let state = Arc::new(Mutex::new(State::default()));
    let alive = Arc::new(AtomicBool::new(true));
    let serial = serial_of(h);
    let serial_key = if serial.trim().is_empty() { 0 } else { peerparty_protocol::input_shm::hid_key(attr.VendorID, attr.ProductID, &serial) };
    let inst_key = peerparty_protocol::input_shm::hid_instance_key(attr.VendorID, attr.ProductID, &path).unwrap_or(0);
    let product = product_of(h);
    let ranges = Ranges {
        x: value_range(pre, 0x01, 0x30),
        y: value_range(pre, 0x01, 0x31),
        z: value_range(pre, 0x01, 0x32),
        rz: value_range(pre, 0x01, 0x35),
        rx: value_range(pre, 0x01, 0x33),
        ry: value_range(pre, 0x01, 0x34),
        hat: value_range(pre, 0x01, 0x39),
        steering: value_range(pre, 0x02, 0xC8),
        throttle: value_range(pre, 0x02, 0xBB),
        brake: value_range(pre, 0x02, 0xC5),
        accel: value_range(pre, 0x02, 0xC4),
        clutch: value_range(pre, 0x02, 0xC6),
    };
    let kind = classify_kind(caps.UsagePage, caps.Usage, &product, ranges.steering.is_some(), ranges.throttle.is_some());
    let entry = Hid { path, vid: attr.VendorID, pid: attr.ProductID, product, style: style_of(attr.VendorID), kind, state: state.clone(), alive: alive.clone(), home: true, stick: 0, serial_key, inst_key };
    let (vid, pid, len) = (attr.VendorID, attr.ProductID, caps.InputReportByteLength as usize);
    let (h, pre) = (h as usize, pre);
    let stop = threads.clone();
    let reader_alive = alive.clone();
    let read = move || {
        let alive = reader_alive;
        let mut buf = vec![0u8; len.max(64)];
        // A generic pad's trigger axes count only if they rest at the bottom of their
        // range in its first report: an axis that's really a stick's rests half way,
        // and would read as a trigger held half down. Racing wheels whose pedals rest
        // inverted at the top (1.0 released -> 0.0 pressed) flip their pedal polarity.
        let mut triggers_mode: Option<u8> = None; // 0 = dropped, 1 = normal, 2 = inverted
        // Ends when the device goes, or when `Pads` is dropped (`Threads::stop_all`
        // cancels a read that waits).
        while !stop.stopping() {
            let mut got = 0u32;
            let ok = unsafe {
                windows_sys::Win32::Storage::FileSystem::ReadFile(h as _, buf.as_mut_ptr(), len as u32, &mut got, std::ptr::null_mut())
            };
            if ok == 0 || got == 0 {
                break;
            }
            let report = &buf[..got as usize];
            let parsed = parse_known(vid, pid, report).or_else(|| {
                let mut s = parse_generic(pre, ranges, report)?;
                let mode = *triggers_mode.get_or_insert_with(|| {
                    if s.lt < 0.25 && s.rt < 0.25 {
                        1
                    } else if kind == DeviceKind::Wheel && s.lt > 0.75 && s.rt > 0.75 {
                        2
                    } else {
                        0
                    }
                });
                match mode {
                    2 => {
                        s.lt = (1.0 - s.lt).clamp(0.0, 1.0);
                        s.rt = (1.0 - s.rt).clamp(0.0, 1.0);
                    }
                    0 => (s.lt, s.rt) = (0.0, 0.0),
                    _ => {}
                }
                Some(s)
            });
            if let Some(s) = parsed {
                *state.lock().unwrap() = s;
            }
        }
        alive.store(false, Ordering::Relaxed);
        unsafe { HidD_FreePreparsedData(pre) };
        unsafe { windows_sys::Win32::Foundation::CloseHandle(h as _) };
    };
    list.lock().unwrap().push(entry);
    if !threads.spawn("peerparty-pad-hid", read) {
        // Stopping, or no thread: the reader never ran, so the device is taken off the
        // list and its handles are freed here.
        list.lock().unwrap().retain(|e| !Arc::ptr_eq(&e.alive, &alive));
        unsafe { HidD_FreePreparsedData(pre) };
        unsafe { windows_sys::Win32::Foundation::CloseHandle(h as _) };
    }
}

/// A HID device's product name ("Controller (XBOX 360 For Windows)"), empty when it has
/// none.
#[cfg(windows)]
fn product_of(h: windows_sys::Win32::Foundation::HANDLE) -> String {
    let mut buf = [0u16; 128];
    let ok = unsafe { windows_sys::Win32::Devices::HumanInterfaceDevice::HidD_GetProductString(h, buf.as_mut_ptr().cast(), (buf.len() * 2) as u32) };
    if !ok {
        return String::new();
    }
    let n = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..n]).trim().to_string()
}

/// An XInput controller's USB ids, from `XInputGetCapabilitiesEx` (xinput1_4's ordinal
/// 108, which XInputGetCapabilities lacks them in).
#[cfg(windows)]
fn xinput_ids(slot: u32) -> Option<(u16, u16)> {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
    type CapsEx = unsafe extern "system" fn(u32, u32, u32, *mut [u8; 32]) -> u32;
    static CAPS_EX: std::sync::OnceLock<Option<CapsEx>> = std::sync::OnceLock::new();
    let f = (*CAPS_EX.get_or_init(|| {
        let wide: Vec<u16> = "xinput1_4.dll".encode_utf16().chain(Some(0)).collect();
        let m = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if m.is_null() {
            return None;
        }
        unsafe { GetProcAddress(m, 108 as *const u8).map(|p| std::mem::transmute::<_, CapsEx>(p)) }
    }))?;
    // XINPUT_CAPABILITIES_EX (32 bytes): XINPUT_CAPABILITIES (20), VID (2), PID (2), version (2), unk1 (2), unk2 (4).
    let mut caps = [0u8; 32];
    (unsafe { f(1, slot, 0, &mut caps) } == 0).then(|| (u16::from_le_bytes([caps[20], caps[21]]), u16::from_le_bytes([caps[22], caps[23]])))
}

/// The product name of the XInput-side HID device (`IG_` in its path) with these ids:
/// what Windows calls an XInput controller ("Controller (XBOX 360 For Windows)").
#[cfg(windows)]
fn xinput_product(vid: u16, pid: u16) -> Option<String> {
    use windows_sys::Win32::Devices::HumanInterfaceDevice::{HIDD_ATTRIBUTES, HidD_GetAttributes};
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
    hid_paths().into_iter().filter(|p| p.to_ascii_lowercase().contains("ig_")).find_map(|path| {
        let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
        // No access asked: enough for its attributes and strings, and never refused.
        let h = unsafe { CreateFileW(wide.as_ptr(), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, std::ptr::null(), OPEN_EXISTING, 0, std::ptr::null_mut()) };
        if h == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut attr: HIDD_ATTRIBUTES = unsafe { std::mem::zeroed() };
        attr.Size = size_of::<HIDD_ATTRIBUTES>() as u32;
        let ok = unsafe { HidD_GetAttributes(h, &mut attr) } && attr.VendorID == vid && attr.ProductID == pid;
        let name = if ok { product_of(h) } else { String::new() };
        unsafe { CloseHandle(h) };
        (!name.is_empty()).then_some(name)
    })
}

/// A controller's name for a player: its product name without the "Controller ( )"
/// Windows wraps some in, else one for its kind (gamepad, wheel, flight stick, joystick).
pub fn friendly_name_for(product: &str, style: Style, kind: DeviceKind) -> String {
    let p = product.trim();
    let p = p.strip_prefix("Controller (").and_then(|r| r.strip_suffix(')')).unwrap_or(p).trim();
    if !p.is_empty() {
        return p.to_string();
    }
    match kind {
        DeviceKind::Wheel => "Racing wheel",
        DeviceKind::FlightStick => "Flight stick",
        DeviceKind::Joystick => "Joystick",
        DeviceKind::Gamepad => match style {
            Style::Xbox => "Xbox controller",
            Style::PlayStation => "PlayStation controller",
            Style::Nintendo => "Nintendo controller",
        },
    }
    .to_string()
}

/// A HID device's serial number, empty when it has none (the game's hook reads the same,
/// `input_shm::hid_key`).
#[cfg(windows)]
fn serial_of(h: windows_sys::Win32::Foundation::HANDLE) -> String {
    let mut buf = [0u16; 128];
    let ok = unsafe { windows_sys::Win32::Devices::HumanInterfaceDevice::HidD_GetSerialNumberString(h, buf.as_mut_ptr().cast(), (buf.len() * 2) as u32) };
    if !ok {
        return String::new();
    }
    let n = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..n])
}

/// Any other gamepad, through Windows' HID parser: buttons 1-4 as the face buttons
/// (south, east, west, north: the common order), 5-6 shoulders, 7-8 back / start, 9-10
/// the stick clicks, 13 home; the hat switch as the d-pad; X / Y as the left stick, and
/// Z / Rz as the right one (DirectInput's usual) unless it has Rx / Ry too. The triggers:
/// Simulation Controls' Brake and Accelerator where it has them, else Z and Rz beside an
/// Rx / Ry right stick, else Z alone beside one (both triggers on one axis, the left
/// above its middle); pads without any of those have digital ones among their buttons.
/// (A trigger axis that doesn't rest at its bottom is dropped by the reader.) Home is also whichever of the
/// usages pads give it instead of a button number: Generic Desktop's System Main Menu
/// (0x85) and Consumer's AC Home (0x223). Sticks and hat are read by their descriptor's
/// `ranges`: a centred stick isn't always 128, and a released hat isn't always 8.
#[cfg(windows)]
fn parse_generic(pre: isize, ranges: Ranges, report: &[u8]) -> Option<State> {
    use windows_sys::Win32::Devices::HumanInterfaceDevice::{HidP_GetUsageValue, HidP_GetUsages, HidP_Input};
    let mut usages = [0u16; 32];
    let mut n = usages.len() as u32;
    let rc = unsafe {
        HidP_GetUsages(HidP_Input, 0x09, 0, usages.as_mut_ptr(), &mut n, pre, report.as_ptr() as *mut _, report.len() as u32)
    };
    if rc != 0x0011_0000 {
        return None;
    }
    let map = [
        (1, SOUTH),
        (2, EAST),
        (3, WEST),
        (4, NORTH),
        (5, LB),
        (6, RB),
        (7, BACK),
        (8, START),
        (9, LSTICK),
        (10, RSTICK),
        (13, HOME),
    ];
    let mut buttons = 0;
    for u in &usages[..n as usize] {
        if let Some((_, b)) = map.iter().find(|(x, _)| x == u) {
            buttons |= b;
        }
    }
    for (page, usage) in [(0x01u16, 0x85u16), (0x0C, 0x223)] {
        let mut other = [0u16; 16];
        let mut m = other.len() as u32;
        let rc = unsafe {
            HidP_GetUsages(HidP_Input, page, 0, other.as_mut_ptr(), &mut m, pre, report.as_ptr() as *mut _, report.len() as u32)
        };
        if rc == 0x0011_0000 && other[..m as usize].contains(&usage) {
            buttons |= HOME;
        }
    }
    let value = |usage: u16| -> Option<u32> {
        let mut v = 0u32;
        let rc = unsafe { HidP_GetUsageValue(HidP_Input, 0x01, 0, usage, &mut v, pre, report.as_ptr() as *mut _, report.len() as u32) };
        (rc == 0x0011_0000).then_some(v)
    };
    if let Some(h) = value(0x39) {
        buttons |= hat_in(h, ranges.hat);
    }
    let pair = |x: u16, rx: Option<Range>, y: u16, ry: Option<Range>| match (value(x), value(y)) {
        (Some(vx), Some(vy)) => Some((stick(vx, rx), -stick(vy, ry))),
        _ => None,
    };
    let sim_raw = |usage: u16| -> Option<u32> {
        let mut v = 0u32;
        let rc = unsafe { HidP_GetUsageValue(HidP_Input, 0x02, 0, usage, &mut v, pre, report.as_ptr() as *mut _, report.len() as u32) };
        (rc == 0x0011_0000).then_some(v)
    };
    let (mut lx, ly) = pair(0x30, ranges.x, 0x31, ranges.y).unwrap_or_else(|| {
        let x = value(0x30).map(|v| stick(v, ranges.x)).unwrap_or(0.0);
        let y = value(0x31).map(|v| -stick(v, ranges.y)).unwrap_or(0.0);
        (x, y)
    });
    if ranges.x.is_none() && let Some(sv) = sim_raw(0xC8) {
        lx = stick(sv, ranges.steering);
    }
    let rxry = ranges.rx.is_some() && ranges.ry.is_some();
    let right = if ranges.z.is_some() && ranges.rz.is_some() && !rxry {
        pair(0x32, ranges.z, 0x35, ranges.rz)
    } else {
        pair(0x33, ranges.rx, 0x34, ranges.ry)
    };
    let (rx, ry) = right.unwrap_or_default();
    let sim = |usage: u16, r: Option<Range>| -> Option<f32> {
        sim_raw(usage).map(|v| pulled_by(v, r))
    };
    let (lt, rt) = if ranges.brake.is_some() || ranges.accel.is_some() {
        (sim(0xC5, ranges.brake).unwrap_or(0.0), sim(0xC4, ranges.accel).unwrap_or(0.0))
    } else if ranges.throttle.is_some() {
        (sim(0xC6, ranges.clutch).unwrap_or(0.0), sim(0xBB, ranges.throttle).unwrap_or(0.0))
    } else if rxry && ranges.z.is_some() && ranges.rz.is_some() {
        (value(0x32).map_or(0.0, |v| pulled_by(v, ranges.z)), value(0x35).map_or(0.0, |v| pulled_by(v, ranges.rz)))
    } else if rxry && ranges.z.is_some() {
        value(0x32).map_or((0.0, 0.0), |v| shared_triggers(stick(v, ranges.z)))
    } else {
        (0.0, 0.0)
    };
    Some(State { buttons, lx, ly, rx, ry, lt, rt })
}

/// A trigger axis, 0 at the bottom of its range to 1 at the top. Without a range, a
/// guess: 8 or 16 bits.
#[cfg(any(windows, test))]
fn pulled_by(v: u32, r: Option<Range>) -> f32 {
    match r {
        Some(r) if r.max > r.min => ((r.signed(v).clamp(r.min as i64, r.max as i64) - r.min as i64) as f64 / (r.max as f64 - r.min as f64)) as f32,
        _ if v <= 255 => trigger(v as u8),
        _ => (v as f32 / 65535.0).clamp(0.0, 1.0),
    }
}

/// Both triggers on one axis (`stick`'s -1..1): the left one above its middle, the
/// right one below.
#[cfg(any(windows, test))]
fn shared_triggers(z: f32) -> (f32, f32) {
    (z.max(0.0), (-z).max(0.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_reports_parse() {
        // DualShock 4 over USB: cross and d-pad right, PS button.
        let mut r = vec![0u8; 64];
        r[0] = 0x01;
        r[1] = 128;
        r[2] = 128;
        r[5] = 0x20 | 2;
        r[7] = 0x01;
        // Right stick full right, R3, L2 all the way.
        r[3] = 255;
        r[4] = 128;
        r[6] = 0x80;
        r[8] = 255;
        let s = parse_known(0x054c, 0x09cc, &r).unwrap();
        assert_eq!(s.buttons, SOUTH | RIGHT | HOME | RSTICK);
        assert!(s.rx > 0.99 && s.ry.abs() < 0.01 && s.lt > 0.99 && s.rt == 0.0, "{s:?}");
        // DualSense over USB: triggers right after the sticks, buttons from byte 7.
        let mut d = vec![0u8; 64];
        d[0] = 0x01;
        d[1..5].copy_from_slice(&[128, 128, 128, 0]);
        d[6] = 200;
        d[8] = 0x20 | 8;
        let s = parse_known(0x054c, 0x0ce6, &d).unwrap();
        assert_eq!(s.buttons, SOUTH);
        assert!(s.ry > 0.99 && s.rt > 0.78 && s.lt == 0.0, "right stick up, R2 most of the way: {s:?}");
        // Switch Pro simple report: A (east) and home.
        let s = parse_known(0x057e, 0x2009, &[0x3f, 0x02, 0x10, 0x08]).unwrap();
        assert_eq!(s.buttons, EAST | HOME);
        // Switch Pro full report: the right stick packed as the left is, ZR.
        let mut n = vec![0u8; 13];
        n[0] = 0x30;
        n[3] = 0x80;
        for at in [6, 9] {
            n[at] = 0x00;
            n[at + 1] = 0x08;
            n[at + 2] = 0x80;
        }
        n[9] = 0xFF;
        n[10] = 0x0F;
        let s = parse_known(0x057e, 0x2009, &n).unwrap();
        assert!(s.rx > 0.99 && s.rt == 1.0 && s.lt == 0.0, "{s:?}");
        // XInput: A, start, d-pad up, both sticks and triggers.
        let mut x = [0u8; STATE_LEN];
        x[4..6].copy_from_slice(&(0x1000u16 | 0x0010 | 0x0001 | 0x0080).to_le_bytes());
        x[6] = 255;
        x[12..14].copy_from_slice(&(-32768i16).to_le_bytes());
        x[14..16].copy_from_slice(&16384i16.to_le_bytes());
        let s = from_xinput(&x);
        assert_eq!(s.buttons, SOUTH | START | UP | RSTICK);
        assert!(s.rx == -1.0 && (s.ry - 0.5).abs() < 0.01 && s.lt == 1.0 && s.rt == 0.0, "{s:?}");
        // Stick folds into the d-pad.
        assert_eq!(State { ly: -0.9, ..Default::default() }.with_stick(), DOWN);
    }

    /// A diagonal push is one direction, the axis pushed further; a held direction
    /// lets go only under 0.35, and turning the stick hands over to the next.
    #[test]
    fn the_stick_is_one_direction_with_hysteresis() {
        let st = |lx: f32, ly: f32| State { lx, ly, ..Default::default() };
        assert_eq!(st(0.6, -0.8).stick(0), DOWN, "down and a little right is down");
        assert_eq!(st(0.8, -0.6).stick(0), RIGHT);
        assert_eq!(st(0.0, 0.45).stick(0), 0, "not yet half way");
        assert_eq!(st(0.0, 0.45).stick(UP), UP, "held: still up");
        assert_eq!(st(0.0, 0.3).stick(UP), 0, "let go");
        assert_eq!(st(0.7, 0.4).stick(UP), UP, "turning: up holds while it's past 0.35");
        assert_eq!(st(0.8, 0.2).stick(UP), RIGHT, "then right takes over");
    }

    /// Generic pads' values read by their descriptor's ranges.
    #[test]
    fn generic_values_follow_their_ranges() {
        let near = |a: f32, b: f32| (a - b).abs() < 0.01;
        // 8-bit unsigned, the common case: ends and middle.
        let u8r = Some(Range::new(0, 255, 8));
        assert!(near(stick(0, u8r), -1.0) && near(stick(255, u8r), 1.0) && near(stick(128, u8r), 0.0));
        // Signed 16-bit: -1 arrives as 0xFFFF and is centred, not full right.
        let s16 = Some(Range::new(-32768, 32767, 16));
        assert!(near(stick(0xFFFF, s16), 0.0) && near(stick(0x8000, s16), -1.0) && near(stick(0x7FFF, s16), 1.0));
        // 10-bit and 12-bit sticks: their own middle is centred.
        assert!(near(stick(512, Some(Range::new(0, 1023, 10))), 0.0));
        assert!(near(stick(2048, Some(Range::new(0, 4095, 12))), 0.0));
        // 65535 written in two bytes reads back as -1: still 16-bit unsigned.
        let wrapped = Some(Range::new(0, -1, 16));
        assert!(near(stick(32768, wrapped), 0.0) && near(stick(65535, wrapped), 1.0));
        // No range: the old guess.
        assert!(near(stick(128, None), 0.0) && near(stick(32768, None), 0.0));
        // Hat 0-7 with 8 as null, hat 1-8 with 0 as null, and 4-way 0-3.
        let h07 = Some(Range::new(0, 7, 4));
        assert_eq!((hat_in(0, h07), hat_in(3, h07), hat_in(8, h07), hat_in(15, h07)), (UP, RIGHT | DOWN, 0, 0));
        let h18 = Some(Range::new(1, 8, 4));
        assert_eq!((hat_in(1, h18), hat_in(8, h18), hat_in(0, h18)), (UP, LEFT | UP, 0));
        let h03 = Some(Range::new(0, 3, 2));
        assert_eq!((hat_in(1, h03), hat_in(3, h03)), (RIGHT, LEFT));
        assert_eq!((hat_in(2, None), hat_in(258, None)), (RIGHT, 0));
    }

    /// One XInput pad on slot 0 whose buttons are `FAKE_BUTTONS`.
    static FAKE_BUTTONS: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(0);
    unsafe extern "system" fn fake_get(pad: u32, s: *mut [u8; STATE_LEN]) -> u32 {
        if pad != 0 {
            return 1167; // ERROR_DEVICE_NOT_CONNECTED
        }
        unsafe { (&mut *s)[4..6].copy_from_slice(&FAKE_BUTTONS.load(Ordering::Relaxed).to_le_bytes()) };
        0
    }

    /// Threads that end by themselves when asked, and one blocked reading something
    /// quiet, all end when stopped; nothing starts afterwards.
    #[test]
    fn reader_threads_stop_and_are_joined() {
        let threads = Threads::new();
        let ran = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        for _ in 0..3 {
            let (t, ran) = (threads.clone(), ran.clone());
            assert!(threads.spawn("test-reader", move || {
                while !t.stopping() {
                    std::thread::sleep(Duration::from_millis(1));
                }
                ran.fetch_add(1, Ordering::SeqCst);
            }));
        }
        // A reader that ended by itself is joined when the next one starts.
        assert!(threads.spawn("test-done", || {}));
        #[cfg(windows)]
        let pipe_ends = {
            use windows_sys::Win32::System::Pipes::CreatePipe;
            let (mut r, mut w) = (std::ptr::null_mut(), std::ptr::null_mut());
            assert_ne!(unsafe { CreatePipe(&mut r, &mut w, std::ptr::null(), 0) }, 0);
            let (rh, t) = (r as usize, threads.clone());
            // Blocked in a read nothing ever answers, like a quiet controller's.
            assert!(threads.spawn("test-blocked", move || {
                while !t.stopping() {
                    let (mut buf, mut got) = ([0u8; 8], 0u32);
                    if unsafe { windows_sys::Win32::Storage::FileSystem::ReadFile(rh as _, buf.as_mut_ptr(), 8, &mut got, std::ptr::null_mut()) } == 0 {
                        break;
                    }
                }
            }));
            (r, w)
        };
        let t0 = Instant::now();
        assert!(threads.stop_all(Duration::from_secs(5)), "every thread ended");
        assert!(t0.elapsed() < Duration::from_secs(2), "promptly: {:?}", t0.elapsed());
        assert_eq!(ran.load(Ordering::SeqCst), 3);
        assert!(threads.handles.lock().unwrap().is_empty());
        assert!(!threads.spawn("too-late", || {}), "nothing starts once stopping");
        #[cfg(windows)]
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(pipe_ends.0);
            windows_sys::Win32::Foundation::CloseHandle(pipe_ends.1);
        }
    }

    /// Dropping `Pads` stops its scan and readers, and waits for them.
    #[test]
    fn pads_stop_their_threads_when_dropped() {
        let mut pads = Pads::new();
        pads.xinput = None;
        pads.poll();
        assert!(pads.scan.is_some(), "the first poll scans");
        let threads = pads.threads.clone();
        drop(pads);
        assert!(threads.stopping());
        assert!(threads.handles.lock().unwrap().is_empty(), "joined");
    }

    /// Each controller apart, by slot: what a session hands out by index.
    #[test]
    fn readings_list_each_controller_apart() {
        let mut pads = Pads::new();
        pads.xinput = Some(fake_second);
        pads.last_scan = Some(Instant::now());
        pads.poll();
        let r = pads.readings();
        assert_eq!(r.len(), 1, "{r:?}");
        let r0 = r[0].as_ref().unwrap();
        assert_eq!((r0.name.as_str(), r0.state.buttons, r0.style), ("XInput slot 1", SOUTH | UP, Style::Xbox));
    }

    /// A controller keeps its seat: the first one seen going away leaves seat 0 empty
    /// and the second stays on seat 1 (its copy doesn't get the first player's); back,
    /// the first takes seat 0 again.
    #[test]
    fn a_controller_keeps_its_seat_while_another_is_away() {
        let _g = FAKE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut pads = Pads::new();
        pads.xinput = Some(fake_two);
        pads.last_scan = Some(Instant::now());
        let names = |pads: &Pads| pads.readings().iter().map(|r| r.as_ref().map(|r| r.name.clone())).collect::<Vec<_>>();
        let (s0, s1) = (Some("XInput slot 0".to_string()), Some("XInput slot 1".to_string()));
        FAKE_SLOT0.store(true, Ordering::Relaxed);
        pads.poll();
        assert_eq!(names(&pads), [s0.clone(), s1.clone()]);
        FAKE_SLOT0.store(false, Ordering::Relaxed);
        pads.poll();
        assert_eq!(names(&pads), [None, s1.clone()], "slot 1 keeps seat 1");
        assert_eq!(pads.per, [0, SOUTH], "its buttons on its own seat");
        FAKE_SLOT0.store(true, Ordering::Relaxed);
        pads.tried = [None; 4];
        pads.poll();
        assert_eq!(names(&pads), [s0, s1]);
    }

    static FAKE_SLOT0: AtomicBool = AtomicBool::new(true);
    /// What slot 0 holds (B, unless a test says otherwise).
    static FAKE_SLOT0_BUTTONS: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(0x2000);
    /// The tests that change FAKE_SLOT0 / FAKE_SLOT0_BUTTONS run one at a time.
    static FAKE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// A controller that's plugged in but never used (a controller app's parked virtual
    /// pad) takes no seat: the one used after it takes seat 0, and it gets seat 1 only
    /// once it's used.
    #[test]
    fn a_controller_takes_a_seat_when_its_first_used() {
        let _g = FAKE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut pads = Pads::new();
        pads.xinput = Some(fake_two);
        pads.last_scan = Some(Instant::now());
        let names = |pads: &Pads| pads.readings().iter().map(|r| r.as_ref().map(|r| r.name.clone())).collect::<Vec<_>>();
        FAKE_SLOT0.store(true, Ordering::Relaxed);
        FAKE_SLOT0_BUTTONS.store(0, Ordering::Relaxed);
        pads.poll();
        assert_eq!(names(&pads), [Some("XInput slot 1".to_string())], "slot 0 idle: no seat");
        assert_eq!(pads.per, [SOUTH]);
        FAKE_SLOT0_BUTTONS.store(0x2000, Ordering::Relaxed);
        pads.poll();
        FAKE_SLOT0_BUTTONS.store(0, Ordering::Relaxed);
        pads.poll();
        assert_eq!(names(&pads), [Some("XInput slot 1".to_string()), Some("XInput slot 0".to_string())], "kept once used");
        FAKE_SLOT0_BUTTONS.store(0x2000, Ordering::Relaxed);
    }

    #[test]
    fn claim_press_sets_on_first_use_and_clears_on_release_and_swap() {
        let (_g, mut pads) = fake_session();
        pads.set_open(vec![Open::Yes, Open::Yes]);
        FAKE_PADS[0].store(0x1000, Ordering::Relaxed);
        FAKE_PADS[1].store(0, Ordering::Relaxed);
        poll(&mut pads);
        let r = pads.readings();
        assert!(r[0].as_ref().unwrap().claim_press, "first_use button press sets claim_press");
        assert!(r[1].is_none());
        // Swapping clears claim_press on both seats even while the button stays held.
        pads.swap(0, 1);
        let r = pads.readings();
        assert!(r[0].is_none());
        assert!(!r[1].as_ref().unwrap().claim_press, "swap clears claim_press");
        // Second pad claims seat 0 via first_use, then releasing clears claim_press.
        FAKE_PADS[1].store(0x2000, Ordering::Relaxed);
        poll(&mut pads);
        assert!(pads.readings()[0].as_ref().unwrap().claim_press);
        FAKE_PADS[1].store(0, Ordering::Relaxed);
        poll(&mut pads);
        assert!(!pads.readings()[0].as_ref().unwrap().claim_press, "button release clears claim_press");
    }

    #[test]
    fn resting_sticks_and_triggers_are_not_use() {
        let rest = State { lx: 0.1, ly: -0.2, rx: 0.05, ry: 0.0, lt: 0.1, rt: 0.0, buttons: 0 };
        assert!(!rest.in_use());
        assert!(State { ly: 0.8, ..rest }.in_use());
        assert!(State { rt: 0.9, ..rest }.in_use());
        assert!(State { buttons: START, ..rest }.in_use());
    }

    /// Slot 0 there while `FAKE_SLOT0` says so (holding `FAKE_SLOT0_BUTTONS`), slot 1
    /// holding A, nothing on the others.
    unsafe extern "system" fn fake_two(pad: u32, s: *mut [u8; STATE_LEN]) -> u32 {
        match pad {
            0 if FAKE_SLOT0.load(Ordering::Relaxed) => {
                unsafe { (&mut *s)[4..6].copy_from_slice(&FAKE_SLOT0_BUTTONS.load(Ordering::Relaxed).to_le_bytes()) };
                0
            }
            1 => {
                unsafe { (&mut *s)[4..6].copy_from_slice(&0x1000u16.to_le_bytes()) };
                0
            }
            _ => 1167,
        }
    }

    /// A pad on XInput slot 1 holding A and up, and nothing on the others.
    unsafe extern "system" fn fake_second(pad: u32, s: *mut [u8; STATE_LEN]) -> u32 {
        if pad != 1 {
            return 1167;
        }
        unsafe { (&mut *s)[4..6].copy_from_slice(&0x1001u16.to_le_bytes()) };
        0
    }

    #[test]
    fn home_counts_only_after_it_was_seen_up() {
        let mut pads = Pads::new();
        pads.xinput = Some(fake_get);
        pads.last_scan = Some(Instant::now());
        let press = |pads: &mut Pads, buttons: u16| {
            FAKE_BUTTONS.store(buttons, Ordering::Relaxed);
            pads.poll();
            !pads.homes.is_empty()
        };
        // Down the first time the pad is seen (Steam Input's pad arriving): nothing.
        assert!(!press(&mut pads, 0x0400));
        assert!(!press(&mut pads, 0));
        assert!(press(&mut pads, 0x0400));
        assert_eq!(pads.homes, [(Some(0), "XInput slot 0".to_string())]);
        assert_eq!(pads.per, [HOME], "its buttons apart");
        assert!(!press(&mut pads, 0x0400));
        // Still down when the game comes back to the front: nothing until it comes up.
        assert!(!press(&mut pads, 0));
        pads.hold_home();
        assert!(!press(&mut pads, 0x0400));
        assert!(!press(&mut pads, 0));
        assert!(press(&mut pads, 0x0400));
    }

    /// XInput slots as the tests set them: `u32::MAX` for an empty slot, else its
    /// `wButtons`.
    static FAKE_PADS: [std::sync::atomic::AtomicU32; 4] = [const { std::sync::atomic::AtomicU32::new(u32::MAX) }; 4];
    /// The tests that use FAKE_PADS run one at a time.
    static FAKE_PADS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    unsafe extern "system" fn fake_pads(pad: u32, s: *mut [u8; STATE_LEN]) -> u32 {
        match FAKE_PADS.get(pad as usize).map(|b| b.load(Ordering::Relaxed)) {
            Some(b) if b != u32::MAX => {
                unsafe { (&mut *s)[4..6].copy_from_slice(&(b as u16).to_le_bytes()) };
                0
            }
            _ => 1167,
        }
    }

    /// Pads reading `FAKE_PADS` (all empty) and the HID devices the test adds.
    fn fake_session() -> (std::sync::MutexGuard<'static, ()>, Pads) {
        let g = FAKE_PADS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        for p in &FAKE_PADS {
            p.store(u32::MAX, Ordering::Relaxed);
        }
        let mut pads = Pads::new();
        pads.xinput = Some(fake_pads);
        pads.wgi = WgiPads::empty();
        pads.last_scan = Some(Instant::now());
        (g, pads)
    }

    /// A poll, with every empty slot tried again (no two-second wait).
    fn poll(pads: &mut Pads) {
        pads.tried = [None; 4];
        pads.notes.clear();
        pads.poll();
    }

    fn set_x(slot: usize, buttons: u32) {
        FAKE_PADS[slot].store(buttons, Ordering::Relaxed);
    }

    /// A HID device on the list, as the scan adds one: its state and liveness to set.
    fn add_hid(pads: &Pads, path: &str, serial_key: u64) -> (Arc<Mutex<State>>, Arc<AtomicBool>) {
        let (state, alive) = (Arc::new(Mutex::new(State::default())), Arc::new(AtomicBool::new(true)));
        let h = Hid { path: path.into(), vid: 0x054c, pid: 0x09cc, product: String::new(), style: Style::PlayStation, kind: DeviceKind::Gamepad, state: state.clone(), alive: alive.clone(), home: true, stick: 0, serial_key, inst_key: 0 };
        pads.hid.lock().unwrap().push(h);
        (state, alive)
    }

    fn names(pads: &Pads) -> Vec<Option<String>> {
        pads.readings().iter().map(|r| r.as_ref().map(|r| r.name.clone())).collect()
    }

    /// A keyboard player's seat takes no controller; one that has been playing with the
    /// keyboard (`Later`) takes one only once the others are held.
    #[test]
    fn controllers_take_the_open_seats_in_order() {
        let (_g, mut pads) = fake_session();
        pads.set_open(vec![Open::Later, Open::No, Open::Yes]);
        set_x(0, 0x1000);
        poll(&mut pads);
        assert_eq!(pads.newly_seated, [(2, "XInput slot 0".to_string())], "past the keyboard players, to player 3");
        set_x(1, 0x2000);
        poll(&mut pads);
        assert_eq!(pads.newly_seated, [(0, "XInput slot 1".to_string())], "the one who was on the keyboard takes the next");
        set_x(2, 0x4000);
        poll(&mut pads);
        assert!(pads.newly_seated.is_empty(), "no seat left");
        assert_eq!(pads.per, [EAST, 0, SOUTH]);
        assert_eq!(pads.spare, WEST, "the seatless one works the focused overlay");
        assert!(pads.notes.iter().any(|n| n.contains("no player's seat is open")), "{:?}", pads.notes);
        // A seat closed lets its controller go.
        pads.set_open(vec![Open::No, Open::No, Open::Yes]);
        assert_eq!(names(&pads), [None, None, Some("XInput slot 0".to_string())]);
    }

    /// One pad read twice (a remapper's virtual Xbox pad and the real one) takes one
    /// seat; the twin takes it over when the first goes away.
    #[test]
    fn one_pad_seen_twice_takes_one_seat() {
        let (_g, mut pads) = fake_session();
        pads.set_open(vec![Open::Yes, Open::Yes]);
        let (ds4, _alive) = add_hid(&pads, "hid-ds4", 7);
        set_x(0, 0x1000);
        *ds4.lock().unwrap() = State { buttons: SOUTH, ..Default::default() };
        poll(&mut pads);
        assert_eq!(names(&pads), [Some("XInput slot 0".to_string()), None], "one seat, not two");
        assert!(pads.notes.iter().any(|n| n.contains("one pad seen twice")), "{:?}", pads.notes);
        assert!(pads.spare == 0, "the twin works nothing of its own");
        set_x(0, 0);
        *ds4.lock().unwrap() = State::default();
        poll(&mut pads);
        // The real one's press a poll behind the virtual one's is the same pad's too.
        set_x(0, 0x2000);
        poll(&mut pads);
        *ds4.lock().unwrap() = State { buttons: EAST, ..Default::default() };
        poll(&mut pads);
        assert_eq!(names(&pads), [Some("XInput slot 0".to_string()), None]);
        // The remapper closes: its pad goes, the real one keeps the seat.
        set_x(0, u32::MAX);
        poll(&mut pads);
        assert_eq!(names(&pads), [Some("HID 054c:09cc".to_string()), None]);
        assert!(pads.notes.iter().any(|n| n.contains("keeps its seat 0")), "{:?}", pads.notes);
    }

    /// Two players (an XInput pad and a HID pad) who happened to press the same button at
    /// once: the second is taken for the first's pad seen twice until their inputs differ,
    /// then takes a seat. Two separate XInput slots pressed at once are never twinned.
    #[test]
    fn a_twin_that_disagrees_is_a_controller_of_its_own() {
        let (_g, mut pads) = fake_session();
        pads.set_open(vec![Open::Yes, Open::Yes]);
        let (hid, _alive) = add_hid(&pads, "hid-twin-check", 99);
        set_x(0, 0x1000);
        *hid.lock().unwrap() = State { buttons: SOUTH, ..Default::default() };
        poll(&mut pads);
        assert_eq!(names(&pads), [Some("XInput slot 0".to_string()), None]);
        set_x(0, 0);
        *hid.lock().unwrap() = State { buttons: EAST, ..Default::default() };
        let mut told = false;
        for _ in 0..TWIN_DISAGREES {
            poll(&mut pads);
            told |= pads.notes.iter().any(|n| n.contains("after all"));
        }
        assert!(told);
        *hid.lock().unwrap() = State::default();
        poll(&mut pads);
        *hid.lock().unwrap() = State { buttons: EAST, ..Default::default() };
        poll(&mut pads);
        assert_eq!(names(&pads), [Some("XInput slot 0".to_string()), Some("HID 054c:09cc".to_string())]);
    }

    /// Two distinct XInput slots pressing the same button at the exact same poll both
    /// claim their own seats (never falsely twinned), and exact-count Auto seats pre-seat
    /// at boot.
    #[test]
    fn distinct_xinput_slots_never_twin_and_exact_auto_pre_seats() {
        let (_g, mut pads) = fake_session();
        pads.set_open(vec![Open::Yes, Open::Yes]);
        set_x(0, 0x1000);
        set_x(1, 0x1000);
        poll(&mut pads);
        assert_eq!(names(&pads), [Some("XInput slot 0".to_string()), Some("XInput slot 1".to_string())]);
        // Exact-count Auto pre-seating at boot (3 pads for 3 Auto seats).
        let mut pads3 = Pads::new();
        pads3.xinput = Some(fake_pads);
        pads3.wgi = WgiPads::empty();
        pads3.last_scan = Some(Instant::now());
        pads3.scanned.store(true, Ordering::Relaxed);
        pads3.set_open(vec![Open::Yes, Open::Yes, Open::Yes]);
        set_x(0, 0);
        set_x(1, 0);
        set_x(2, 0);
        poll(&mut pads3);
        assert_eq!(names(&pads3), [Some("XInput slot 0".into()), Some("XInput slot 1".into()), Some("XInput slot 2".into())]);
        // Analog-only remapper twin (stick pushed, no buttons) is suppressed as a twin,
        // and a drifting stick never blocks a fresh button press from claiming a seat.
        let mut pads4 = Pads::new();
        pads4.xinput = Some(fake_pads);
        pads4.wgi = WgiPads::empty();
        pads4.last_scan = Some(Instant::now());
        pads4.set_open(vec![Open::Yes, Open::Yes]);
        let (h, _a) = add_hid(&pads4, "hid-drift", 55);
        *h.lock().unwrap() = State { lx: 0.7, ..Default::default() };
        set_x(0, u32::MAX);
        set_x(1, u32::MAX);
        set_x(2, u32::MAX);
        // Suppose seat 0 is temporarily closed while stick is already drifted, then opens:
        // a fresh button press still claims seat 0 even though `used` stayed true.
        pads4.set_open(vec![Open::No, Open::No]);
        poll(&mut pads4);
        pads4.set_open(vec![Open::Yes, Open::No]);
        *h.lock().unwrap() = State { lx: 0.7, buttons: SOUTH, ..Default::default() };
        poll(&mut pads4);
        assert_eq!(names(&pads4)[0], Some("HID 054c:09cc".into()));
    }

    /// A HID pad is found again by its serial after coming back on another path; a seat
    /// whose controller is away goes to a new one only when no other seat is free.
    #[test]
    fn seats_follow_serials_and_are_reused_last() {
        let (_g, mut pads) = fake_session();
        pads.set_open(vec![Open::Yes, Open::Yes]);
        let (a, a_alive) = add_hid(&pads, "usb-path-a", 42);
        *a.lock().unwrap() = State { buttons: NORTH, ..Default::default() };
        poll(&mut pads);
        assert_eq!(pads.newly_seated, [(0, "HID 054c:09cc".to_string())]);
        // Unplugged, back over Bluetooth on another path.
        a_alive.store(false, Ordering::Relaxed);
        poll(&mut pads);
        assert_eq!(names(&pads), [None, None]);
        let (b, b_alive) = add_hid(&pads, "bt-path-b", 42);
        *b.lock().unwrap() = State { buttons: NORTH, ..Default::default() };
        poll(&mut pads);
        assert!(pads.newly_seated.is_empty(), "{:?}", pads.newly_seated);
        assert_eq!(names(&pads), [Some("HID 054c:09cc".to_string()), None], "its own seat again");
        // Player 1's pad away and player 2 seated: a third pad takes player 1's seat.
        set_x(0, 0x1000);
        poll(&mut pads);
        assert_eq!(pads.newly_seated, [(1, "XInput slot 0".to_string())]);
        b_alive.store(false, Ordering::Relaxed);
        poll(&mut pads);
        set_x(1, 0x2000);
        poll(&mut pads);
        assert_eq!(pads.newly_seated, [(0, "XInput slot 1".to_string())]);
        assert!(pads.notes.iter().any(|n| n.contains("is away, so XInput slot 1 takes it")), "{:?}", pads.notes);
    }

    /// The overlay swaps two players' controllers, or frees one's for the next pressed.
    #[test]
    fn seats_swap_and_free() {
        let (_g, mut pads) = fake_session();
        pads.set_open(vec![Open::Yes, Open::Yes]);
        set_x(0, 0x1000);
        poll(&mut pads);
        set_x(1, 0x2000);
        poll(&mut pads);
        pads.swap(0, 1);
        poll(&mut pads);
        assert_eq!(names(&pads), [Some("XInput slot 1".to_string()), Some("XInput slot 0".to_string())]);
        assert_eq!(pads.per, [EAST, SOUTH]);
        let info = pads.seat_info();
        assert_eq!(info[0].as_ref().map(|i| (i.name.as_str(), i.here)), Some(("XInput slot 1", true)));
        pads.free(1);
        assert_eq!(pads.seat_info()[1], None);
        set_x(0, 0);
        poll(&mut pads);
        set_x(0, 0x1000);
        poll(&mut pads);
        assert_eq!(pads.newly_seated, [(1, "XInput slot 0".to_string())], "the next one pressed takes it");
    }

    /// Generic pads' triggers: one axis each, or both on one; the Switch Pro's simple
    /// Bluetooth report has its sticks after the hat.
    #[test]
    fn generic_triggers_and_switch_sticks() {
        let near = |a: f32, b: f32| (a - b).abs() < 0.01;
        let r = Some(Range::new(0, 1023, 10));
        assert!(near(pulled_by(0, r), 0.0) && near(pulled_by(1023, r), 1.0) && near(pulled_by(512, r), 0.5));
        assert!(near(pulled_by(255, None), 1.0) && near(pulled_by(65535, None), 1.0));
        assert_eq!(shared_triggers(0.8), (0.8, 0.0));
        assert_eq!(shared_triggers(-0.5), (0.0, 0.5));
        let mut r = vec![0x3f, 0, 0, 8];
        for v in [0xFFFFu16, 0x8000, 0x0000, 0x8000] {
            r.extend_from_slice(&v.to_le_bytes());
        }
        let s = parse_known(0x057e, 0x2009, &r).unwrap();
        assert!(near(s.lx, 1.0) && near(s.ly, 0.0) && near(s.rx, -1.0) && near(s.ry, 0.0), "{s:?}");
    }

    #[test]
    fn device_pins_and_kind_classification() {
        assert_eq!(DevicePin::parse("xinput:0"), Some(DevicePin::XInput(0)));
        assert_eq!(DevicePin::parse("xinput:3"), Some(DevicePin::XInput(3)));
        assert_eq!(DevicePin::parse("xinput:4"), None);
        let w = DevicePin::Wgi(0x0123_4567_89ab_cdef);
        assert_eq!(DevicePin::parse(&w.to_token()), Some(w));
        let h = DevicePin::Hid(0xfedc_ba98_7654_3210);
        assert_eq!(DevicePin::parse(&h.to_token()), Some(h));
        assert_eq!(DevicePin::parse("wgi:0"), None);
        assert_eq!(classify_kind(0x02, 0x02, "", false, false), DeviceKind::Wheel);
        assert_eq!(classify_kind(0x02, 0x01, "", false, false), DeviceKind::FlightStick);
        assert_eq!(classify_kind(0x01, 0x04, "G29 Driving Force Racing Wheel", false, false), DeviceKind::Wheel);
        assert_eq!(classify_kind(0x01, 0x04, "HOTAS Warthog", false, false), DeviceKind::FlightStick);
        assert_eq!(classify_kind(0x01, 0x05, "Wireless Controller", false, false), DeviceKind::Gamepad);
        assert!(is_supported_hid_usage(0x01, 0x08) && is_supported_hid_usage(0x02, 0x02) && !is_supported_hid_usage(0x01, 0x06));
    }

    /// Pinned devices bind immediately without pressing a button and stay protected from
    /// unpinned controllers; unambiguous explicit `Controller` seats pre-seat once scanned.
    #[test]
    fn pinned_and_explicit_seats_pre_seat_at_boot() {
        let (_g, mut pads) = fake_session();
        pads.scanned.store(true, Ordering::Relaxed);
        pads.set_open(vec![Open::No, Open::Yes, Open::Yes]);
        pads.set_pins(vec![None, Some(DevicePin::XInput(1)), None]);
        pads.set_explicit_pads(vec![false, true, true]);
        set_x(0, 0);
        set_x(1, 0);
        poll(&mut pads);
        assert_eq!(names(&pads), [None, Some("XInput slot 1".into()), Some("XInput slot 0".into())]);
        // A pinned seat rejects other controllers even when its pinned pad is unplugged.
        let mut pads2 = Pads::new();
        pads2.xinput = Some(fake_pads);
        pads2.wgi = WgiPads::empty();
        pads2.last_scan = Some(Instant::now());
        pads2.scanned.store(true, Ordering::Relaxed);
        pads2.set_open(vec![Open::Yes, Open::Yes]);
        pads2.set_pins(vec![Some(DevicePin::XInput(2)), None]);
        set_x(0, 0x1000);
        set_x(1, u32::MAX);
        poll(&mut pads2);
        assert_eq!(names(&pads2), [None, Some("XInput slot 0".into())], "unpinned pad skips pinned seat 0");
    }

    /// More than 4 Xbox controllers: slots 0..3 use XInput while #5+ route through WGI
    /// as virtual pads, and WGI mirrors of XInput 0..3 are suppressed as twins.
    #[test]
    fn more_than_four_xbox_controllers_route_via_wgi() {
        let (_g, mut pads) = fake_session();
        pads.set_open(vec![Open::Yes; 6]);
        for s in 0..4 {
            set_x(s, 0);
        }
        let make_wgi = |id: u64, buttons: u32| WgiPad { id, vid: 0x045E, pid: 0x0B12, product: format!("Xbox Pad {id}"), state: State { buttons, ..Default::default() } };
        // 6 Xbox controllers total: 4 visible in XInput + all 6 in WGI.
        pads.wgi.set_fake(vec![
            make_wgi(1, 0),
            make_wgi(2, 0),
            make_wgi(3, 0),
            make_wgi(4, 0),
            make_wgi(5, SOUTH),
            make_wgi(6, EAST),
        ]);
        poll(&mut pads);
        // Controllers #5 and #6 claim seats 0 and 1 via WGI (`xinput: None` -> VirtualPad).
        let r = pads.readings();
        assert_eq!(r[0].as_ref().map(|x| (x.xinput.is_none(), x.state.buttons)), Some((true, SOUTH)));
        assert_eq!(r[1].as_ref().map(|x| (x.xinput.is_none(), x.state.buttons)), Some((true, EAST)));
        // Pressing A on XInput slot 0 + its WGI mirror #1 at the same moment claims ONE seat, not two.
        set_x(0, 0x1000);
        pads.wgi.set_fake(vec![
            make_wgi(1, SOUTH),
            make_wgi(2, 0),
            make_wgi(3, 0),
            make_wgi(4, 0),
            make_wgi(5, 0),
            make_wgi(6, 0),
        ]);
        poll(&mut pads);
        assert_eq!(names(&pads)[2], Some("XInput slot 0".into()));
        assert_eq!(names(&pads)[3], None, "WGI mirror of XInput slot 0 suppressed as twin");
        // Device list exposes XInput 1..4 plus Extended #5 and #6 (no duplicates).
        let list = pads.device_list();
        assert_eq!(list.len(), 6, "{list:?}");
        assert!(list.iter().any(|d| d.id == "xinput:0" && d.badge == "XInput 1"));
        assert!(list.iter().any(|d| d.id == DevicePin::Wgi(5).to_token() && d.badge == "Extended #5"));
        assert!(list.iter().any(|d| d.id == DevicePin::Wgi(6).to_token() && d.badge == "Extended #6"));
    }

    #[test]
    fn tentative_auto_preseat_migrates_until_confirmed_and_defers_when_ambiguous() {
        // 1 pad + 2 Auto seats: Seat 0 gets tentative pre-seat (no boot toast), Seat 1 stays empty.
        let (_g, mut pads) = fake_session();
        pads.scanned.store(true, Ordering::Release);
        pads.set_open(vec![Open::Yes, Open::Yes]);
        set_x(0, 0);
        poll(&mut pads);
        assert_eq!(names(&pads), [Some("XInput slot 0".into()), None]);
        assert!(pads.is_tentative(0), "partial Auto pre-seat is tentative");
        assert!(pads.newly_seated.is_empty(), "tentative pre-seat suppresses boot toast");
        assert!(pads.has_any_physical_pad());

        // KB/M on Seat 0 migrates the untouched tentative pad to Seat 1.
        let moved = pads.migrate_tentative(0);
        assert_eq!(moved, Some((1, "XInput slot 0".into())));
        assert_eq!(names(&pads), [None, Some("XInput slot 0".into())]);
        assert!(!pads.is_tentative(0));
        assert!(pads.is_tentative(1));

        // First real button press confirms Seat 1 and emits newly_confirmed; migration is then refused.
        set_x(0, 0x1000);
        poll(&mut pads);
        assert!(!pads.is_tentative(1), "first real input confirms tentative seat");
        assert_eq!(pads.newly_confirmed, [(1, "XInput slot 0".into())]);
        assert_eq!(pads.migrate_tentative(1), None, "confirmed seat resists migration");
    }

    #[test]
    fn three_pads_with_two_auto_seats_defers_to_standby() {
        let (_g, mut pads) = fake_session();
        pads.scanned.store(true, Ordering::Release);
        pads.set_open(vec![Open::Yes, Open::Yes]);
        set_x(0, 0);
        set_x(1, 0);
        set_x(2, 0);
        poll(&mut pads);
        assert_eq!(names(&pads), [None, None], "3 pads > 2 Auto seats must not guess");
        assert!(pads.has_any_physical_pad());
    }

    #[test]
    fn closed_pinned_seat_releases_controller_to_claim_remaining_seats() {
        let (_g, mut pads) = fake_session();
        pads.scanned.store(true, Ordering::Release);
        pads.set_pins(vec![Some(DevicePin::XInput(0)), Some(DevicePin::XInput(1))]);
        pads.set_open(vec![Open::Yes, Open::Yes]);
        set_x(0, 0);
        poll(&mut pads);
        assert_eq!(names(&pads), [Some("XInput slot 0".into()), None]);

        // Player 1 exits (seat 0 closes). Its pin must no longer lock XInput slot 0 out
        // from claiming Player 2's offline-pinned seat on button press.
        pads.set_open(vec![Open::No, Open::Yes]);
        poll(&mut pads);
        assert_eq!(names(&pads), [None, None]);

        set_x(0, 0x1000);
        poll(&mut pads);
        assert_eq!(names(&pads), [None, Some("XInput slot 0".into())]);
    }

    #[test]
    fn in_use_non_nav_ignores_dpad_and_left_stick() {
        let idle = State::default();
        assert!(!idle.in_use_non_nav());

        // D-pad directions and Left Stick must NOT trigger in_use_non_nav.
        for dir in [UP, DOWN, LEFT, RIGHT] {
            let s = State { buttons: dir, ..State::default() };
            assert!(s.in_use());
            assert!(!s.in_use_non_nav(), "D-pad {dir:#x} must not light up UI nav");
        }
        let lstick = State { lx: 0.9, ly: -0.8, ..State::default() };
        assert!(lstick.in_use());
        assert!(!lstick.in_use_non_nav(), "Left stick must not light up UI nav");

        // Face buttons, triggers, and right stick MUST still trigger in_use_non_nav.
        assert!(State { buttons: SOUTH, ..State::default() }.in_use_non_nav());
        assert!(State { lt: 0.8, ..State::default() }.in_use_non_nav());
        assert!(State { rt: 0.8, ..State::default() }.in_use_non_nav());
        assert!(State { rx: -0.9, ..State::default() }.in_use_non_nav());
        assert!(State { ry: 0.9, ..State::default() }.in_use_non_nav());
    }

    #[test]
    fn disambiguate_device_labels_numbers_duplicates_only() {
        let mut devs = vec![
            DeviceInfo {
                id: "xinput:0".into(),
                label: "Xbox Controller".into(),
                badge: "XInput 1".into(),
                kind: DeviceKind::Gamepad,
                style: Style::Xbox,
                active: false,
            },
            DeviceInfo {
                id: "hid:054c:0ce6:1".into(),
                label: "DualSense".into(),
                badge: "PlayStation".into(),
                kind: DeviceKind::Gamepad,
                style: Style::PlayStation,
                active: false,
            },
            DeviceInfo {
                id: "xinput:1".into(),
                label: "Xbox Controller".into(),
                badge: "XInput 2".into(),
                kind: DeviceKind::Gamepad,
                style: Style::Xbox,
                active: false,
            },
        ];
        disambiguate_device_labels(&mut devs);
        assert_eq!(devs[0].label, "Xbox Controller #1");
        assert_eq!(devs[1].label, "DualSense");
        assert_eq!(devs[2].label, "Xbox Controller #2");
    }
}
