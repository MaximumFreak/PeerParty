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

pub use hid::friendly_name_for;
#[cfg(unix)]
pub(crate) use hid::style_of;
#[cfg(not(windows))]
use hid::xinput;
#[cfg(windows)]
use hid::xinput_pair;

use peerparty_base::sync::{Condvar, Mutex};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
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

#[derive(Default)]
struct ScanState {
    pending: bool,
    running: bool,
    stop: bool,
}

/// Single reusable background scan worker thread (`peerparty-pad-scan`) that parks on a
/// `Condvar` between scans instead of spawning a new OS thread every scan interval.
struct ScanWorker {
    state: Arc<(Mutex<ScanState>, Condvar)>,
    worker: Option<JoinHandle<()>>,
}

impl ScanWorker {
    fn new() -> Self {
        Self {
            state: Arc::new((Mutex::new(ScanState::default()), Condvar::new())),
            worker: None,
        }
    }

    fn is_idle(&self) -> bool {
        if self.worker.is_none() {
            return true;
        }
        let st = self.state.0.lock();
        !st.running && !st.pending
    }

    fn trigger(
        &mut self,
        hid: &Arc<Mutex<Vec<Hid>>>,
        #[cfg(windows)] x_ig: &Arc<Mutex<Vec<IgHid>>>,
        scanned: &Arc<AtomicBool>,
        threads: &Arc<Threads>,
    ) {
        if self.worker.is_none() {
            {
                let mut st = self.state.0.lock();
                st.pending = true;
                st.stop = false;
            }
            let state = Arc::clone(&self.state);
            let hid = Arc::clone(hid);
            #[cfg(windows)]
            let x_ig = Arc::clone(x_ig);
            let scanned = Arc::clone(scanned);
            let threads = Arc::clone(threads);
            match std::thread::Builder::new()
                .name("peerparty-pad-scan".into())
                .spawn(move || {
                    loop {
                        {
                            let (lock, cv) = &*state;
                            let mut st = lock.lock();
                            while !st.pending && !st.stop {
                                st = cv.wait(st);
                            }
                            if st.stop {
                                break;
                            }
                            st.pending = false;
                            st.running = true;
                        }
                        #[cfg(windows)]
                        hid::scan_hid(&hid, &x_ig, &threads);
                        #[cfg(not(windows))]
                        hid::scan_hid(&hid, &threads);
                        scanned.store(true, Ordering::Release);
                        {
                            let (lock, _) = &*state;
                            let mut st = lock.lock();
                            st.running = false;
                        }
                    }
                }) {
                Ok(handle) => {
                    self.worker = Some(handle);
                }
                Err(_) => {
                    let mut st = self.state.0.lock();
                    st.pending = false;
                }
            }
            return;
        }
        let (lock, cv) = &*self.state;
        let mut st = lock.lock();
        st.pending = true;
        cv.notify_one();
    }

    fn stop(&mut self, wait: Duration) {
        {
            let (lock, cv) = &*self.state;
            let mut st = lock.lock();
            st.stop = true;
            cv.notify_one();
        }
        if let Some(t) = self.worker.take() {
            let until = Instant::now() + wait;
            while !t.is_finished() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(5));
            }
            if t.is_finished() {
                let _ = t.join();
            }
        }
    }
}

static PAD_INPUT_SEQ: AtomicU64 = AtomicU64::new(0);
static PAD_HOME_SEQ: AtomicU64 = AtomicU64::new(0);
static INPUT_WAKE: Mutex<Option<Arc<dyn Fn() + Send + Sync>>> = Mutex::new(None);
#[cfg(test)]
pub(crate) static TEST_WAKE_LOCK: Mutex<()> = Mutex::new(());

/// Registers a callback invoked immediately whenever an event-driven HID/evdev gamepad
/// reader publishes a meaningfully changed `State` (e.g. waking `desktop::wait`).
pub fn set_input_wake(wake: Option<Arc<dyn Fn() + Send + Sync>>) {
    *INPUT_WAKE.lock() = wake;
}

/// Monotonic counter incremented whenever any event-driven HID/evdev gamepad state changes.
pub fn input_seq() -> u64 {
    PAD_INPUT_SEQ.load(Ordering::Acquire)
}

/// Monotonic counter incremented whenever any event-driven HID/evdev gamepad transitions
/// `HOME` or `QUICK_ACCESS` (forces a full host tick so overlay/shell opens immediately).
pub fn home_seq() -> u64 {
    PAD_HOME_SEQ.load(Ordering::Acquire)
}

/// Quantizes `State` to wire precision (`buttons` exact, `u8` triggers, 12-bit sticks
/// truncated toward zero) so sub-0.05% analog ADC jitter around center on continuous
/// 250-1000 Hz Windows HID reports does not spuriously wake the session host loop.
fn quantized_state(s: State) -> (u32, u8, u8, i16, i16, i16, i16) {
    let trig = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    let axis = |v: f32| ((v.clamp(-1.0, 1.0) * 32767.0).round() as i16) / 16;
    (
        s.buttons,
        trig(s.lt),
        trig(s.rt),
        axis(s.lx),
        axis(s.ly),
        axis(s.rx),
        axis(s.ry),
    )
}

/// Writes `next` into `state` and, when the quantized state actually changed, bumps
/// `PAD_INPUT_SEQ` (plus `PAD_HOME_SEQ` on `HOME`/`QUICK_ACCESS` transitions) and invokes
/// the registered host wake callback so the session loop publishes `MultiPadsBlock`
/// without waiting for a periodic 60 Hz tick.
pub(crate) fn publish_hid_state(state: &Mutex<State>, next: State) -> bool {
    let mut guard = state.lock();
    let prev = *guard;
    if quantized_state(prev) == quantized_state(next) {
        return false;
    }
    *guard = next;
    drop(guard);
    PAD_INPUT_SEQ.fetch_add(1, Ordering::AcqRel);
    if (prev.buttons ^ next.buttons) & (HOME | QUICK_ACCESS) != 0 {
        PAD_HOME_SEQ.fetch_add(1, Ordering::AcqRel);
    }
    let cb = INPUT_WAKE.lock().clone();
    if let Some(wake) = cb {
        wake();
    }
    true
}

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
/// Steam Deck Quick Access ("...") button (Desktop Mode overlay trigger; never forwarded to games).
pub const QUICK_ACCESS: u32 = 1 << 15;
/// Digital trigger bits for UI page-jump navigation (`Pads::triggers`).
pub const TRIG_LT: u8 = 1 << 0;
pub const TRIG_RT: u8 = 1 << 1;

/// Subtle UI haptic feedback presets for Linux / Steam Deck evdev (`FF_RUMBLE`)
/// and Windows XInput (`XInputSetState`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Haptic {
    /// Crisp micro-tick on tile focus, page-jump, category, or tab change.
    Tick = 1,
    /// Slightly firmer pulse when launching a game from the controller.
    Launch = 2,
}

impl Haptic {
    pub fn from_u8(v: u8) -> Option<Haptic> {
        match v {
            1 => Some(Haptic::Tick),
            2 => Some(Haptic::Launch),
            _ => None,
        }
    }

    /// Returns `(duration_ms, strong_magnitude, weak_magnitude)` shared by Linux
    /// `FF_RUMBLE` and Windows `XInputSetState`.
    pub const fn params(self) -> (u16, u16, u16) {
        match self {
            Haptic::Tick => (24, 0, 0x2600),
            Haptic::Launch => (42, 0x1600, 0x3600),
        }
    }
}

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
    #[cfg_attr(
        not(windows),
        allow(dead_code, reason = "used only on Windows targets")
    )]
    Joystick,
}

pub use peerparty_rt::DevicePin;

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
        self.buttons != 0
            || [self.lx, self.ly, self.rx, self.ry]
                .iter()
                .any(|v| v.abs() > 0.5)
            || self.lt > 0.5
            || self.rt > 0.5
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
        let (x, y) = if self.lx.abs() >= self.ly.abs() {
            (self.lx, 0.0)
        } else {
            (0.0, self.ly)
        };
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

/// One controller read on a thread of its own: a HID device on Windows, an evdev one on
/// Linux. The thread writes `state` and clears `alive` when the device goes.
pub(crate) struct Hid {
    pub(crate) path: String,
    #[cfg(unix)]
    pub(crate) bus: u16,
    pub(crate) vid: u16,
    pub(crate) pid: u16,
    /// Preformatted log name (`"HID vvvv:pppp"`) so `Pads::poll` does not format per tick.
    pub(crate) name: Arc<str>,
    /// Its product name, as the device gives it ("" for none).
    pub(crate) product: String,
    pub(crate) style: Style,
    pub(crate) kind: DeviceKind,
    pub(crate) state: Arc<Mutex<State>>,
    pub(crate) alive: Arc<AtomicBool>,
    #[cfg(target_os = "linux")]
    pub(crate) ff: Option<Arc<Mutex<crate::linux_pads::FfHandle>>>,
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
        let shared = all.iter().any(|o| {
            !Arc::ptr_eq(&o.alive, &self.alive)
                && o.alive.load(Ordering::Relaxed)
                && o.serial_key == self.serial_key
        });
        if self.serial_key != 0 && !shared {
            self.serial_key
        } else {
            self.inst_key
        }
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
        Arc::new(Threads {
            stop: AtomicBool::new(false),
            handles: Mutex::new(Vec::new()),
        })
    }

    /// Whether the threads have been asked to end.
    pub(crate) fn stopping(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    /// Runs `f` on a thread of its own, kept to be joined; false (nothing started) once
    /// stopping, or when the thread can't start.
    pub(crate) fn spawn(&self, name: &str, f: impl FnOnce() + Send + 'static) -> bool {
        let mut handles = self.handles.lock();
        if self.stopping() {
            return false;
        }
        let Ok(t) = std::thread::Builder::new().name(name.into()).spawn(f) else {
            return false;
        };
        // The ones that ended (their device went) are joined as new ones start.
        let (done, running): (Vec<_>, Vec<_>) = std::mem::take(&mut *handles)
            .into_iter()
            .partition(|t| t.is_finished());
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
        let mut handles = std::mem::take(&mut *self.handles.lock());
        loop {
            let (done, running): (Vec<_>, Vec<_>) =
                handles.into_iter().partition(|t| t.is_finished());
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
    pub style: Style,
    /// "XInput slot 0", "HID 054c:0ce6".
    pub name: String,
    /// Connected now (a seat keeps a controller that went away, for its return).
    pub here: bool,
}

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
    /// Logged once when WGI overflow activates or boot pre-seating defers to first use.
    wgi_overflow_logged: bool,
    preseat_defer_logged: bool,
    /// Extended Xbox / GIP controllers via `Windows.Gaming.Input` (for 5+ controllers).
    wgi: WgiPads,
    wgi_snap: Vec<WgiPad>,
    wgi_stick: HashMap<u64, u32>,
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
    /// Cached `(Seat, pin_key)` per alive `Hid`, refreshed only when the `Hid` list changes.
    hid_meta_sig: u64,
    hid_meta: Vec<(Seat, u64)>,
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
            wgi_overflow_logged: false,
            preseat_defer_logged: false,
            wgi: WgiPads::start(),
            wgi_snap: Vec::new(),
            wgi_stick: HashMap::new(),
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
            hid_meta_sig: 0,
            hid_meta: Vec::new(),
            #[cfg(windows)]
            ig_snap: Vec::new(),
        }
    }

    /// Fires a subtle UI haptic pulse on the active controller when supported (Linux
    /// evdev `FF_RUMBLE` or Windows `XInputSetState`).
    #[cfg_attr(
        not(any(target_os = "linux", windows)),
        allow(unused_variables, reason = "used only on Linux and Windows")
    )]
    pub fn rumble(&mut self, haptic: Haptic) {
        #[cfg(target_os = "linux")]
        {
            let target = {
                let hid = self.hid.lock();
                let active = hid.iter().find(|h| {
                    h.alive.load(Ordering::Acquire) && h.ff.is_some() && h.state.lock().in_use()
                });
                let last_active = self.hid_last_active.as_deref().and_then(|path| {
                    hid.iter().find(|h| {
                        h.alive.load(Ordering::Acquire) && h.ff.is_some() && h.path == path
                    })
                });
                active
                    .or(last_active)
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
                .find(|&s| self.connected[s as usize] && self.x_state[s as usize].in_use())
                .or_else(|| self.x_last_active.filter(|&s| self.connected[s as usize]))
                .or_else(|| (0..4u32).find(|&s| self.connected[s as usize]));
            let Some(slot) = slot else {
                return;
            };
            if let Some((prev_slot, _)) = self.x_rumble_until
                && prev_slot != slot
            {
                self.x_rumble_until = None;
                let zero = XInputVibration::default();
                unsafe { set(prev_slot, &zero) };
            }
            let (dur_ms, strong, weak) = haptic.params();
            let vib = XInputVibration {
                left: strong,
                right: weak,
            };
            if unsafe { set(slot, &vib) } == 0 {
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
            if !self.connected[slot as usize] {
                self.x_rumble_until = None;
            } else if Instant::now() >= until {
                self.x_rumble_until = None;
                if let Some(set) = self.xinput_set {
                    let zero = XInputVibration::default();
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
            unsafe { set(slot, &zero) };
        }
    }

    pub(super) fn trigger_scan(&mut self) {
        self.scanner.trigger(
            &self.hid,
            #[cfg(windows)]
            &self.x_ig,
            &self.scanned,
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
            crate::input_hub::raw_hotplug_active()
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
    let v: Vec<&str> = all
        .iter()
        .filter(|(x, _)| b & x != 0)
        .map(|(_, n)| *n)
        .collect();
    if v.is_empty() {
        "-".into()
    } else {
        v.join(" + ")
    }
}
