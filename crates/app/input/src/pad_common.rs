//! Leaf module holding shared gamepad types, button bitmasks, `Hid`, `Threads`,
//! wake/publish globals, `style_of`, and minimal Linux evdev event constants so
//! `pad`, `linux_pads`, `steamdeck_hid`, and `input_hub` form a strict DAG.

use peerparty_base::sync::Mutex;
pub use peerparty_rt::DevicePin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// South face button (A / Cross / B).
pub const SOUTH: u32 = 1 << 0;
/// East face button (B / Circle / A).
pub const EAST: u32 = 1 << 1;
/// West face button (X / Square / Y).
pub const WEST: u32 = 1 << 2;
/// North face button (Y / Triangle / X).
pub const NORTH: u32 = 1 << 3;
/// Left bumper / shoulder button.
pub const LB: u32 = 1 << 4;
/// Right bumper / shoulder button.
pub const RB: u32 = 1 << 5;
/// Back / View / Create / Minus button.
pub const BACK: u32 = 1 << 6;
/// Start / Menu / Options / Plus button.
pub const START: u32 = 1 << 7;
/// Home / Guide / PlayStation button.
pub const HOME: u32 = 1 << 8;
/// D-pad Up.
pub const UP: u32 = 1 << 9;
/// D-pad Down.
pub const DOWN: u32 = 1 << 10;
/// D-pad Left.
pub const LEFT: u32 = 1 << 11;
/// D-pad Right.
pub const RIGHT: u32 = 1 << 12;
/// Left stick click (L3).
pub const LSTICK: u32 = 1 << 13;
/// Right stick click (R3).
pub const RSTICK: u32 = 1 << 14;
/// Steam Deck Quick Access ("...") button (Desktop Mode overlay trigger; never forwarded to games).
pub const QUICK_ACCESS: u32 = 1 << 15;
/// Digital left trigger bit for UI page-jump navigation (`Pads::triggers`).
pub const TRIG_LT: u8 = 1 << 0;
/// Digital right trigger bit for UI page-jump navigation (`Pads::triggers`).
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
    /// Converts a raw wire byte back into a `Haptic` preset, if valid.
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

/// Trait implemented by Linux `FfHandle` so `Hid` does not depend on `linux_pads`.
#[cfg(target_os = "linux")]
pub(crate) trait RumbleSink: Send {
    fn pulse(&mut self, haptic: Haptic);
}

/// Button glyph style for a controller family.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Style {
    /// Xbox-style A/B/X/Y glyphs.
    #[default]
    Xbox,
    /// PlayStation-style Cross/Circle/Square/Triangle glyphs.
    PlayStation,
    /// Nintendo-style B/A/Y/X glyphs.
    Nintendo,
}

/// The glyphs for a pad by its USB vendor.
pub(crate) fn style_of(vid: u16) -> Style {
    match vid {
        0x054c => Style::PlayStation,
        0x057e => Style::Nintendo,
        _ => Style::Xbox,
    }
}

/// What kind of physical controller a device is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum DeviceKind {
    /// Standard gamepad.
    #[default]
    Gamepad,
    /// Racing wheel and pedals.
    Wheel,
    /// Flight stick / HOTAS.
    FlightStick,
    /// Generic joystick.
    Joystick,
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
    /// Controller category (gamepad, wheel, flight stick, or joystick).
    pub kind: DeviceKind,
    /// Glyph style for UI button prompts.
    pub style: Style,
    /// Currently receiving input (button down, stick/wheel deflected, or trigger/pedal pressed).
    pub active: bool,
}

/// Normalized controller input state across all backends.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct State {
    /// Logical button bitmask (`SOUTH`, `EAST`, `WEST`, `NORTH`, ...).
    pub buttons: u32,
    /// Left stick horizontal axis, -1..1, right positive.
    pub lx: f32,
    /// Left stick vertical axis, -1..1, up positive.
    pub ly: f32,
    /// Right stick horizontal axis, -1..1, right positive.
    pub rx: f32,
    /// Right stick vertical axis, -1..1, up positive.
    pub ry: f32,
    /// Left trigger, 0 (released) to 1.
    pub lt: f32,
    /// Right trigger, 0 (released) to 1.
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
pub(crate) fn disambiguate_device_labels(devs: &mut [DeviceInfo]) {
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
    pub(crate) ff: Option<Arc<Mutex<Box<dyn RumbleSink>>>>,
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

static PAD_INPUT_SEQ: AtomicU64 = AtomicU64::new(0);
static PAD_HOME_SEQ: AtomicU64 = AtomicU64::new(0);
static INPUT_WAKE: Mutex<Option<Arc<dyn Fn() + Send + Sync>>> = Mutex::new(None);
static WAKE_GEN: AtomicU64 = AtomicU64::new(0);
#[cfg(test)]
pub(crate) static TEST_WAKE_LOCK: Mutex<()> = Mutex::new(());

/// Registers a callback invoked immediately whenever an event-driven HID/evdev gamepad
/// reader publishes a meaningfully changed `State` (e.g. waking `desktop::wait`).
pub fn set_input_wake(wake: Option<Arc<dyn Fn() + Send + Sync>>) {
    *INPUT_WAKE.lock() = wake;
    WAKE_GEN.fetch_add(1, Ordering::Release);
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
pub(crate) fn quantized_state(s: State) -> (u32, u8, u8, i16, i16, i16, i16) {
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
    let wake_gen = WAKE_GEN.load(Ordering::Acquire);
    type WakeCacheEntry = (u64, Option<Arc<dyn Fn() + Send + Sync>>);
    thread_local! {
        static CACHED_WAKE: std::cell::RefCell<WakeCacheEntry> =
            const { std::cell::RefCell::new((u64::MAX, None)) };
    }
    let wake = CACHED_WAKE.with(|cell| {
        if cell.borrow().0 != wake_gen {
            let cb = INPUT_WAKE.lock().clone();
            *cell.borrow_mut() = (wake_gen, cb);
        }
        cell.borrow().1.clone()
    });
    if let Some(wake) = wake {
        wake();
    }
    true
}

/// The threads reading controllers: a flag that asks them to end, and their handles,
/// joined by `stop_all` (which `Pads` calls when it's dropped).
pub(crate) struct Threads {
    pub(crate) stop: AtomicBool,
    pub(crate) handles: Mutex<Vec<JoinHandle<()>>>,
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
    // SAFETY: `t` is an unjoined `JoinHandle` whose underlying Win32 thread handle is valid.
    unsafe { windows_sys::Win32::System::IO::CancelSynchronousIo(t.as_raw_handle() as _) };
}

/// Linux's readers wait in `poll` with a timeout, and see `stop` by themselves.
#[cfg(not(windows))]
fn wake(_t: &JoinHandle<()>) {}

/// Tracks whether the Windows Raw Input hotplug notification listener is active.
/// Stored in this leaf module so `pad` does not depend on `input_hub`.
#[cfg(windows)]
pub(crate) static RAW_HOTPLUG_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Returns `true` when the Windows Raw Input hotplug notification listener is active.
#[cfg(windows)]
pub(crate) fn raw_hotplug_active() -> bool {
    RAW_HOTPLUG_ACTIVE.load(Ordering::Acquire)
}

/// Synchronization event type (`EV_SYN`).
pub const EV_SYN: u16 = 0x00;
/// Key/button event type (`EV_KEY`).
pub const EV_KEY: u16 = 0x01;
/// Packet delimiter synchronization code (`SYN_REPORT`).
pub const SYN_REPORT: u16 = 0;
/// Ring-buffer overflow synchronization code (`SYN_DROPPED`).
pub const SYN_DROPPED: u16 = 3;

/// Case-insensitive ASCII substring search shared by HID and evdev device classifiers.
pub(crate) fn contains_ascii_ci(haystack: &str, needle: &[u8]) -> bool {
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle))
}

/// One `input_event`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Event {
    /// Event type (`EV_SYN`, `EV_KEY`, `EV_ABS`, etc.).
    pub kind: u16,
    /// Event code within `kind`.
    pub code: u16,
    /// Event payload value.
    pub value: i32,
}
