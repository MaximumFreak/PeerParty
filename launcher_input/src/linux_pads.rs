//! Controllers on Linux, from evdev (`/dev/input/event*`): every device with gamepad
//! buttons gets a reader thread that turns its `input_event`s into `host::pad`'s logical
//! layout (the same `Hid` entries Windows' HID readers make, so `Pads::poll` treats them
//! alike). The physical pads, the Steam Deck's own controls and the virtual pads Steam
//! Input makes all show up there; a logged-in user may read them (systemd gives the
//! active session access to joysticks).
//!
//! The translation (`Translate`) is plain code with tests; opening and reading devices
//! is Unix-only.

use crate::pad::{
    BACK, DOWN, EAST, HOME, LB, LEFT, LSTICK, NORTH, RB, RIGHT, RSTICK, SOUTH, START, State, UP,
    WEST,
};

/// Registers a callback invoked immediately whenever any Linux evdev/hidraw gamepad
/// reader publishes a changed `State` (e.g. waking the session host condvar).
#[cfg(any(unix, test))]
pub fn set_input_wake(wake: Option<std::sync::Arc<dyn Fn() + Send + Sync>>) {
    crate::pad::set_input_wake(wake);
}

/// Monotonic counter incremented whenever any Linux evdev/hidraw gamepad state changes.
#[cfg(any(unix, test))]
pub fn input_seq() -> u64 {
    crate::pad::input_seq()
}

/// Writes `next` into `state` and, when the state actually changed, bumps `PAD_INPUT_SEQ`
/// and invokes the registered host wake callback so the session loop pushes the new state
/// to `input_shm` without waiting for a periodic poll tick.
#[cfg(any(unix, test))]
pub(crate) fn publish_state(state: &peerparty_base::sync::Mutex<State>, next: State) -> bool {
    crate::pad::publish_hid_state(state, next)
}

/// `struct input_event`: `timeval` (two `c_long` words), then type (u16), code (u16), value (i32).
#[cfg(unix)]
pub const EVENT_SIZE: usize = std::mem::size_of::<libc::input_event>();
#[cfg(not(unix))]
pub const EVENT_SIZE: usize = 24;

pub const EV_SYN: u16 = 0x00;
pub const EV_KEY: u16 = 0x01;
pub const EV_ABS: u16 = 0x03;
#[cfg(any(target_os = "linux", test))]
pub const EV_FF: u16 = 0x15;
#[cfg(any(target_os = "linux", test))]
pub const FF_RUMBLE: u16 = 0x50;
pub const SYN_REPORT: u16 = 0;
pub const SYN_DROPPED: u16 = 3;

pub const ABS_X: u16 = 0x00;
pub const ABS_Y: u16 = 0x01;
/// The kernel's gamepad layout: Z / Rz the triggers, Rx / Ry the right stick.
pub const ABS_Z: u16 = 0x02;
pub const ABS_RX: u16 = 0x03;
pub const ABS_RY: u16 = 0x04;
pub const ABS_RZ: u16 = 0x05;
/// Digital triggers, on pads without trigger axes.
pub const BTN_TL2: u16 = 0x138;
pub const BTN_TR2: u16 = 0x139;
pub const ABS_HAT0X: u16 = 0x10;
pub const ABS_HAT0Y: u16 = 0x11;

/// Returns cumulative system suspend time in seconds (`CLOCK_BOOTTIME - CLOCK_MONOTONIC`)
/// on Linux, or `0` on non-Linux targets. When this value jumps by `>= 1` between ticks,
/// the host (e.g. Steam Deck) has just woken from real kernel sleep — with zero false
/// positives during reactive UI idle pauses.
#[cfg(any(target_os = "linux", test))]
pub fn suspend_secs() -> u64 {
    #[cfg(target_os = "linux")]
    unsafe {
        let mut mono: libc::timespec = std::mem::zeroed();
        let mut boot: libc::timespec = std::mem::zeroed();
        if libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut mono) == 0
            && libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut boot) == 0
        {
            return (boot.tv_sec - mono.tv_sec).max(0) as u64;
        }
    }
    0
}

/// `BTN_SOUTH`: the button every gamepad has (`BTN_GAMEPAD`).
pub const BTN_SOUTH: u16 = 0x130;

/// One `input_event`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Event {
    pub kind: u16,
    pub code: u16,
    pub value: i32,
}

/// The whole events in what one `read` gave (a partial one at the end is dropped: the
/// kernel only hands out whole events).
pub fn events(buf: &[u8]) -> impl Iterator<Item = Event> + '_ {
    let base = EVENT_SIZE - 8;
    buf.as_chunks::<EVENT_SIZE>().0.iter().map(move |e| Event {
        kind: u16::from_ne_bytes([e[base], e[base + 1]]),
        code: u16::from_ne_bytes([e[base + 2], e[base + 3]]),
        value: i32::from_ne_bytes([e[base + 4], e[base + 5], e[base + 6], e[base + 7]]),
    })
}

/// Extracts the numeric index from a `/dev/input/event<N>` path (or bare `event<N>` name)
/// so `scan()` orders `event2` before `event10`.
#[cfg(any(unix, test))]
pub(crate) fn event_node_num(path: &str) -> Option<u32> {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.strip_prefix("event")?.parse::<u32>().ok()
}

/// True for Steam Input's virtual Xbox 360 `uinput` pad (`BUS_VIRTUAL = 0x06`).
#[cfg(any(unix, test))]
pub(crate) fn is_virtual_xbox_pad(bus: u16, product: &str) -> bool {
    bus == 0x06 && product.to_ascii_lowercase().contains("microsoft x-box")
}

/// Extracts the trailing numeric pad index from a Steam Input virtual Xbox 360 name
/// (e.g. `"Microsoft X-Box 360 pad 0"` -> `Some(0)`, `"Microsoft X-Box 360 pad 1"` -> `Some(1)`).
#[cfg(any(unix, test))]
pub(crate) fn virtual_xbox_pad_index(product: &str) -> Option<u32> {
    product.trim().rsplit_once(' ')?.1.parse::<u32>().ok()
}

/// True for an external physical (non-virtual) controller — i.e., not `BUS_VIRTUAL` (0x06)
/// and not the Steam Deck's own built-in controller (`28de:1205`).
#[cfg(any(unix, test))]
pub(crate) fn is_external_physical_pad(bus: u16, vid: u16, pid: u16) -> bool {
    bus != 0x06
        && !(vid == crate::steamdeck_hid::VALVE_VID && pid == crate::steamdeck_hid::STEAM_DECK_PID)
}

/// Minimal identity of a live or candidate evdev/hidraw pad used for Steam Input
/// virtual-pad deduplication.
#[cfg(any(unix, test))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PadSummary {
    pub path: String,
    pub bus: u16,
    pub vid: u16,
    pub pid: u16,
    pub product: String,
}

/// Outcome of reconciling Steam Input virtual Xbox 360 pads against live physical pads.
#[cfg(any(unix, test))]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct VirtualPadPlan {
    /// Existing open virtual pad paths that are now redundant and must be evicted.
    pub evict_paths: Vec<String>,
    /// Newly discovered virtual pad paths that should be opened.
    pub open_paths: Vec<String>,
}

/// Decides which Steam Input virtual Xbox 360 pads (`BUS_VIRTUAL = 0x06`) to keep,
/// open, or evict given the currently alive pads (`existing`) and newly probed virtual
/// pad candidates (`new_virtual`).
///
/// Steam Input mirrors every managed physical controller onto a virtual `uinput` Xbox
/// 360 pad (`28de:11ff` or `045e:028e`, named `"Microsoft X-Box 360 pad N"`), regardless
/// of the physical controller's own VID/PID (e.g. a DualSense `054c:0df2` is mirrored as
/// `28de:11ff`).
///
/// Rules:
/// - On a Steam Deck (`has_deck_hw == true`), the built-in controller (`28de:1205`)
///   defers to Steam Input's virtual pad when Steam is running, so 1 virtual slot
///   (preferring the lowest `"pad N"` index, i.e. `pad 0`) is reserved for the Deck
///   unless direct `hidraw:` owns it without any `28de:11ff` virtual pad present.
/// - On non-Deck Linux (`has_deck_hw == false`), 0 virtual slots are reserved.
/// - Each alive external physical pad (`bus != 0x06` and not `28de:1205`) accounts for
///   up to 1 redundant virtual pad beyond the reserved Deck slot.
/// - Any remaining virtual pads beyond `deck_reserved + external_physical` (e.g. Remote
///   Play or a controller with no physical evdev gamepad) are kept.
/// - Virtual pads are prioritized by `(virtual_xbox_pad_index, event_node_num, path)` so
///   `pad 0` is always kept ahead of `pad 1`, `pad 2`, etc., regardless of scan or
///   hotplug arrival order.
#[cfg(any(unix, test))]
pub(crate) fn plan_virtual_pads(
    existing: &[PadSummary],
    new_virtual: &[PadSummary],
    has_deck_hw: bool,
    has_steam_companion: bool,
) -> VirtualPadPlan {
    let external_physical = existing
        .iter()
        .filter(|p| is_external_physical_pad(p.bus, p.vid, p.pid))
        .count();

    let mut all_virtual: Vec<(&PadSummary, bool)> = Vec::new();
    for p in existing {
        if is_virtual_xbox_pad(p.bus, &p.product) {
            all_virtual.push((p, true));
        }
    }
    for p in new_virtual {
        if is_virtual_xbox_pad(p.bus, &p.product)
            && !all_virtual.iter().any(|(e, _)| e.path == p.path)
        {
            all_virtual.push((p, false));
        }
    }

    all_virtual.sort_by(|(a, _), (b, _)| {
        virtual_xbox_pad_index(&a.product)
            .unwrap_or(u32::MAX)
            .cmp(&virtual_xbox_pad_index(&b.product).unwrap_or(u32::MAX))
            .then_with(|| {
                event_node_num(&a.path)
                    .unwrap_or(u32::MAX)
                    .cmp(&event_node_num(&b.path).unwrap_or(u32::MAX))
            })
            .then_with(|| a.path.cmp(&b.path))
    });

    let has_hidraw_deck = existing
        .iter()
        .any(|p| p.path.starts_with(crate::steamdeck_hid::HIDRAW_PATH_PREFIX));
    // Reserve 1 virtual Xbox pad slot for the Deck ONLY when direct `hidraw:` is unavailable.
    // Once `steamdeck_hid` is reading `28de:1205` directly, it covers the Deck itself so
    // redundant Steam Input `28de:11ff` mirrors are suppressed/evicted, keeping exact 1:1
    // hardware seating. When `has_steam_companion` is true, the Deck's own `28de:11ff` mirror
    // is already attached internally to `steamdeck_hid` and excluded from `existing`/`new_virtual`,
    // so only `external_physical` remains to be subtracted from `all_virtual`.
    let deck_reserved = usize::from(has_deck_hw && !has_hidraw_deck);
    let physical_covered = external_physical + usize::from(has_hidraw_deck && !has_steam_companion);

    let total_virtual = all_virtual.len();
    let keep_virtual =
        total_virtual.min(deck_reserved.max(total_virtual.saturating_sub(physical_covered)));

    let mut plan = VirtualPadPlan::default();
    for (idx, (pad, is_existing)) in all_virtual.into_iter().enumerate() {
        if idx < keep_virtual {
            if !is_existing {
                plan.open_paths.push(pad.path.clone());
            }
        } else if is_existing {
            plan.evict_paths.push(pad.path.clone());
        }
    }
    plan
}

/// A key or button code as the logical layout's button.
///
/// When `xbox_labels` is false (Linux gamepad spec: `hid-playstation`, `hid-nintendo`),
/// `0x133` (`BTN_NORTH`) maps to `NORTH` and `0x134` (`BTN_WEST`) maps to `WEST`.
/// When `xbox_labels` is true (`xpad`, `xpadneo`, Steam Input virtual Xbox 360 pads on
/// Steam Deck), the driver maps by label: `0x133` (`BTN_X`) is physical `WEST` (X) and
/// `0x134` (`BTN_Y`) is physical `NORTH` (Y).
pub fn button_for(code: u16, xbox_labels: bool) -> Option<u32> {
    Some(match code {
        0x130 => SOUTH,
        0x131 => EAST,
        0x133 => {
            if xbox_labels {
                WEST
            } else {
                NORTH
            }
        }
        0x134 => {
            if xbox_labels {
                NORTH
            } else {
                WEST
            }
        }
        0x136 => LB,
        0x137 => RB,
        0x13a => BACK,
        0x13b => START,
        0x13c => HOME,
        0x13d => LSTICK,
        0x13e => RSTICK,
        0x220 => UP,
        0x221 => DOWN,
        0x222 => LEFT,
        0x223 => RIGHT,
        _ => return None,
    })
}

/// A key or button code as the logical layout's button (kernel positional mapping).
#[cfg(test)]
pub fn button(code: u16) -> Option<u32> {
    button_for(code, false)
}

/// Returns true for Linux drivers that map `0x133` (`BTN_X`) to physical `WEST` and
/// `0x134` (`BTN_Y`) to physical `NORTH` (`xpad`, `xpadneo`, `xone`, and Steam Input's
/// virtual Xbox 360 `uinput` pad). Spec-compliant drivers (`hid-playstation`,
/// `hid-nintendo`, raw `hid-steam`, and generic HID pads) return false so they keep
/// the Linux kernel's positional mapping.
pub fn uses_xbox_labels(bus: u16, vid: u16, product: &str) -> bool {
    if matches!(vid, 0x054c | 0x057e) {
        return false;
    }
    if vid == 0x045e {
        return true;
    }
    let lower = product.to_ascii_lowercase();
    if bus == 0x06 && (lower.contains("x-box") || lower.contains("xbox")) {
        return true;
    }
    lower.contains("x-box")
        || lower.contains("xbox")
        || lower.contains("xinput")
        || lower.contains("x-input")
}

/// An absolute axis's range (`EVIOCGABS`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AbsRange {
    pub min: i32,
    pub max: i32,
}

impl AbsRange {
    /// `v` as -1..1 across the range (its middle is 0).
    pub fn unit(self, v: i32) -> f32 {
        if self.max <= self.min {
            return 0.0;
        }
        let half = (f64::from(self.max) - f64::from(self.min)) / 2.0;
        let mid = f64::from(self.min) + half;
        ((f64::from(v.clamp(self.min, self.max)) - mid) / half) as f32
    }
}

/// The sticks' and triggers' ranges (a device without them reads as signed 16-bit
/// sticks and 8-bit triggers, the common ones).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ranges {
    pub x: AbsRange,
    pub y: AbsRange,
    pub rx: AbsRange,
    pub ry: AbsRange,
    pub z: AbsRange,
    pub rz: AbsRange,
}

impl Default for Ranges {
    fn default() -> Ranges {
        let r = AbsRange {
            min: -32768,
            max: 32767,
        };
        let t = AbsRange { min: 0, max: 255 };
        Ranges {
            x: r,
            y: r,
            rx: r,
            ry: r,
            z: t,
            rz: t,
        }
    }
}

impl AbsRange {
    /// `v` as 0..1 across the range: a trigger's travel.
    pub fn travel(self, v: i32) -> f32 {
        (self.unit(v) + 1.0) / 2.0
    }
}

/// One device's events into its state: changes gather until the kernel's `SYN_REPORT`
/// closes the packet, which hands out the whole state.
#[derive(Clone, Debug, Default)]
pub struct Translate {
    pub ranges: Ranges,
    /// True for `xpad` / `xpadneo` / Steam Input virtual Xbox 360 pads where `0x133`
    /// (`BTN_X`) is physical `WEST` and `0x134` (`BTN_Y`) is physical `NORTH`.
    pub xbox_labels: bool,
    buttons: u32,
    hat_x: i32,
    hat_y: i32,
    lx: f32,
    ly: f32,
    rx: f32,
    ry: f32,
    lt: f32,
    rt: f32,
    /// Events were dropped (`SYN_DROPPED`): what comes until the next report is stale.
    dropped: bool,
}

impl Translate {
    #[cfg(test)]
    pub fn new(ranges: Ranges) -> Translate {
        Translate {
            ranges,
            ..Default::default()
        }
    }

    pub fn with_xbox_labels(ranges: Ranges, xbox_labels: bool) -> Translate {
        Translate {
            ranges,
            xbox_labels,
            ..Default::default()
        }
    }

    /// Takes one event; at the end of a packet, the state it leaves.
    pub fn apply(&mut self, e: Event) -> Option<State> {
        match (e.kind, e.code) {
            (EV_SYN, SYN_DROPPED) => {
                self.dropped = true;
                None
            }
            (EV_SYN, SYN_REPORT) => {
                if std::mem::take(&mut self.dropped) {
                    // The buffer overflowed: start again from rest rather than keep a
                    // button down whose release was lost.
                    *self = Translate::with_xbox_labels(self.ranges, self.xbox_labels);
                }
                Some(self.state())
            }
            _ if self.dropped => None,
            (EV_KEY, code @ (BTN_TL2 | BTN_TR2)) => {
                let v = if e.value != 0 { 1.0 } else { 0.0 };
                if code == BTN_TL2 {
                    self.lt = v
                } else {
                    self.rt = v
                }
                None
            }
            (EV_KEY, code) => {
                if let Some(b) = button_for(code, self.xbox_labels) {
                    // 1 down, 2 autorepeat (still down), 0 up.
                    if e.value != 0 {
                        self.buttons |= b
                    } else {
                        self.buttons &= !b
                    }
                }
                None
            }
            (EV_ABS, ABS_X) => {
                self.lx = self.ranges.x.unit(e.value);
                None
            }
            // evdev's Y grows downwards; the layout's up is positive.
            (EV_ABS, ABS_Y) => {
                self.ly = -self.ranges.y.unit(e.value);
                None
            }
            (EV_ABS, ABS_RX) => {
                self.rx = self.ranges.rx.unit(e.value);
                None
            }
            (EV_ABS, ABS_RY) => {
                self.ry = -self.ranges.ry.unit(e.value);
                None
            }
            (EV_ABS, ABS_Z) => {
                self.lt = self.ranges.z.travel(e.value);
                None
            }
            (EV_ABS, ABS_RZ) => {
                self.rt = self.ranges.rz.travel(e.value);
                None
            }
            (EV_ABS, ABS_HAT0X) => {
                self.hat_x = e.value.signum();
                None
            }
            (EV_ABS, ABS_HAT0Y) => {
                self.hat_y = e.value.signum();
                None
            }
            _ => None,
        }
    }

    pub fn state(&self) -> State {
        let hat = match self.hat_x {
            -1 => LEFT,
            1 => RIGHT,
            _ => 0,
        } | match self.hat_y {
            -1 => UP,
            1 => DOWN,
            _ => 0,
        };
        State {
            buttons: self.buttons | hat,
            lx: self.lx,
            ly: self.ly,
            rx: self.rx,
            ry: self.ry,
            lt: self.lt,
            rt: self.rt,
        }
    }
}

#[cfg(target_os = "linux")]
pub(crate) use device::{FfHandle, clear_non_gamepads, watch_hotplug};
#[cfg(unix)]
pub(crate) use device::{list_kbm_devices, list_kbm_devices_with_wake, scan};

/// Linux UAPI `<linux/input.h>` force-feedback structs for `EVIOCSFF` (`FF_RUMBLE`).
#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Default)]
#[repr(C)]
pub struct FfTrigger {
    pub button: u16,
    pub interval: u16,
}

#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Default)]
#[repr(C)]
pub struct FfReplay {
    pub length: u16,
    pub delay: u16,
}

#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Default)]
#[repr(C)]
pub struct FfRumbleEffect {
    pub strong_magnitude: u16,
    pub weak_magnitude: u16,
}

#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy)]
#[repr(C)]
pub union FfUnion {
    pub rumble: FfRumbleEffect,
    /// Matches `sizeof(struct ff_periodic_effect)` (32 bytes on 64-bit, 28 bytes on 32-bit).
    #[cfg(target_pointer_width = "64")]
    _pad: [usize; 4],
    #[cfg(not(target_pointer_width = "64"))]
    _pad: [u32; 7],
}

#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy)]
#[repr(C)]
pub struct FfEffect {
    pub kind: u16,
    pub id: i16,
    pub direction: u16,
    pub trigger: FfTrigger,
    pub replay: FfReplay,
    pub u: FfUnion,
}

#[cfg(any(target_os = "linux", test))]
impl FfEffect {
    pub fn rumble(
        id: i16,
        duration_ms: u16,
        strong_magnitude: u16,
        weak_magnitude: u16,
    ) -> FfEffect {
        // Zero-initialize all struct padding and unused union tail bytes before handing
        // the buffer to `ioctl(EVIOCSFF)`.
        let mut eff: FfEffect = unsafe { std::mem::zeroed() };
        eff.kind = FF_RUMBLE;
        eff.id = id;
        eff.replay = FfReplay {
            length: duration_ms,
            delay: 0,
        };
        eff.u = FfUnion {
            rumble: FfRumbleEffect {
                strong_magnitude,
                weak_magnitude,
            },
        };
        eff
    }
}

/// `_IOC(_IOC_WRITE, 'E', 0x80, sizeof(struct ff_effect))` (`EVIOCSFF`).
#[cfg(any(target_os = "linux", test))]
pub const fn eviocsff_ioctl() -> u32 {
    (1u32 << 30) | ((std::mem::size_of::<FfEffect>() as u32) << 16) | (0x45 << 8) | 0x80
}

/// True if a `/dev/input` entry name is an evdev event node (`event0`, `event12`, ...).
pub fn is_event_node_name(name: &str) -> bool {
    name.strip_prefix("event")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

/// Stable 64-bit FNV-1a hash for `EVIOCGUNIQ` / `EVIOCGPHYS` device pinning keys.
fn fnv1a64(bytes: &[u8]) -> u64 {
    peerparty_base::hash::fnv1a64(bytes)
}

/// Finding and reading the devices.
#[cfg(unix)]
mod device {
    use peerparty_base::sync::Mutex;
    use std::io::Read;
    use std::os::fd::AsRawFd;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::{AbsRange, BTN_SOUTH, EVENT_SIZE, Ranges, Translate, events, fnv1a64};
    use crate::input_hub::{KbmDeviceInfo, KbmKind};
    use crate::pad::{DeviceKind, Hid, Threads, style_of};

    /// How long a quiet reader/hotplug thread waits before checking `Threads::stopping`.
    /// 500 ms cuts idle wakeups 5x on Steam Deck while keeping shutdown responsive.
    const POLL_MS: i32 = 500;

    /// Non-gamepad `/dev/input/event*` paths already probed and rejected, so the 3-second
    /// fallback scan doesn't reopen and `ioctl` 15-30 non-gamepad devices on Steam Deck.
    /// Cleared whenever `inotify` reports a `/dev/input` change.
    static NON_GAMEPADS: Mutex<Vec<String>> = Mutex::new(Vec::new());

    /// `_IOC(_IOC_READ, 'E', nr, size)`.
    const fn ior(nr: u32, size: u32) -> libc::c_ulong {
        ((2u32 << 30) | (size << 16) | (0x45 << 8) | nr) as libc::c_ulong
    }

    /// `EVIOCGID`: bus, vendor, product, version.
    const EVIOCGID: libc::c_ulong = ior(0x02, 8);
    /// `EVIOCGNAME(128)`: the device's name.
    const EVIOCGNAME: libc::c_ulong = ior(0x06, 128);
    /// `EVIOCGPHYS(128)`: physical USB/Bluetooth topology path (for `inst_key`).
    const EVIOCGPHYS: libc::c_ulong = ior(0x07, 128);
    /// `EVIOCGUNIQ(128)`: unique hardware serial / MAC address (for `serial_key`).
    const EVIOCGUNIQ: libc::c_ulong = ior(0x08, 128);
    /// `EVIOCGKEY(96)`: current live key/button state bitmap on open.
    const EVIOCGKEY: libc::c_ulong = ior(0x18, 96);
    /// `EVIOCGBIT(0, 4)`: supported event types (`EV_KEY`, `EV_REL`, `EV_ABS`).
    const EVIOCGBIT_EV: libc::c_ulong = ior(0x20, 4);
    /// `EVIOCGBIT(EV_KEY, 96)`: which keys and buttons it has (KEY_MAX is 0x2ff).
    const EVIOCGBIT_KEY: libc::c_ulong = ior(0x21, 96);
    /// `EVIOCGBIT(EV_FF, 16)`: supported force-feedback effects (`FF_RUMBLE` = 0x50).
    #[cfg(target_os = "linux")]
    const EVIOCGBIT_FF: libc::c_ulong = ior(0x35, 16);
    /// `EVIOCSFF`: upload or update a force-feedback effect.
    #[cfg(target_os = "linux")]
    const EVIOCSFF: libc::c_ulong = super::eviocsff_ioctl() as libc::c_ulong;
    /// `EVIOCGABS(axis)`: an axis's value, minimum, maximum, fuzz, flat, resolution.
    const fn eviocgabs(axis: u16) -> libc::c_ulong {
        ior(0x40 + axis as u32, 24)
    }

    /// Returns true if an `ioctl(EVIOCSFF)` or `write` errno indicates the evdev device
    /// is gone, revoked, or unsupported so further FF pulses should be permanently disabled.
    #[cfg(target_os = "linux")]
    pub(super) fn is_fatal_ff_errno(errno: i32) -> bool {
        matches!(
            errno,
            libc::ENODEV
                | libc::ENXIO
                | libc::EBADF
                | libc::EACCES
                | libc::EPERM
                | libc::EIO
                | libc::ENOTTY
                | libc::EOPNOTSUPP
        )
    }

    /// Owns an independent non-blocking read-write evdev fd for uploading and triggering
    /// subtle `FF_RUMBLE` UI pulses without sharing file status flags with the reader.
    #[cfg(target_os = "linux")]
    pub struct FfHandle {
        file: std::fs::File,
        effect_id: i16,
        last_at: Option<std::time::Instant>,
        disabled: bool,
    }

    #[cfg(target_os = "linux")]
    impl FfHandle {
        pub(crate) fn pulse(&mut self, haptic: crate::pad::Haptic) {
            use std::io::Write;
            if self.disabled {
                return;
            }
            let now = std::time::Instant::now();
            if haptic == crate::pad::Haptic::Tick
                && self.last_at.is_some_and(|t| {
                    now.saturating_duration_since(t) < std::time::Duration::from_millis(40)
                })
            {
                return;
            }
            let (ms, strong, weak) = haptic.params();
            let mut effect = super::FfEffect::rumble(self.effect_id, ms, strong, weak);
            if unsafe { libc::ioctl(self.file.as_raw_fd(), EVIOCSFF, &mut effect) } < 0 {
                if std::io::Error::last_os_error()
                    .raw_os_error()
                    .is_some_and(is_fatal_ff_errno)
                {
                    self.disabled = true;
                    return;
                }
                // If the driver evicted our FF slot across suspend/resume, reset to `-1` and retry once.
                if self.effect_id >= 0 {
                    self.effect_id = -1;
                    effect = super::FfEffect::rumble(-1, ms, strong, weak);
                    if unsafe { libc::ioctl(self.file.as_raw_fd(), EVIOCSFF, &mut effect) } < 0 {
                        if std::io::Error::last_os_error()
                            .raw_os_error()
                            .is_some_and(is_fatal_ff_errno)
                        {
                            self.disabled = true;
                        }
                        return;
                    }
                } else {
                    return;
                }
            }
            self.effect_id = effect.id;
            self.last_at = Some(now);
            let mut ev: libc::input_event = unsafe { std::mem::zeroed() };
            ev.type_ = super::EV_FF;
            ev.code = effect.id as u16;
            ev.value = 1;
            let bytes = unsafe {
                std::slice::from_raw_parts(
                    (&ev as *const libc::input_event).cast::<u8>(),
                    std::mem::size_of::<libc::input_event>(),
                )
            };
            if let Err(e) = self.file.write(bytes)
                && e.kind() != std::io::ErrorKind::WouldBlock
                && e.raw_os_error().is_some_and(is_fatal_ff_errno)
            {
                self.disabled = true;
            }
        }
    }

    fn read_ioctl_str(fd: libc::c_int, req: libc::c_ulong) -> String {
        let mut buf = [0u8; 128];
        if unsafe { libc::ioctl(fd, req, buf.as_mut_ptr()) } > 0 {
            let n = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            String::from_utf8_lossy(&buf[..n]).trim().to_string()
        } else {
            String::new()
        }
    }

    fn classify_kind(product: &str, keys: &[u8; 96]) -> DeviceKind {
        let lower = product.to_ascii_lowercase();
        let has = |code: u16| keys[usize::from(code / 8)] & (1 << (code % 8)) != 0;
        // BTN_GEAR_DOWN (0x150) / BTN_GEAR_UP (0x151) or steering-wheel product names.
        if has(0x150)
            || has(0x151)
            || lower.contains("wheel")
            || lower.contains("driving force")
            || lower.contains("fanatec")
        {
            return DeviceKind::Wheel;
        }
        if lower.contains("hotas") || lower.contains("flight") || lower.contains("joystick") {
            return DeviceKind::FlightStick;
        }
        DeviceKind::Gamepad
    }

    /// Enumerates physical keyboards and mice visible in `/dev/input/event*` (static descriptors only).
    fn enumerate_kbm_devices() -> Vec<KbmDeviceInfo> {
        let Ok(dir) = std::fs::read_dir("/dev/input") else {
            return Vec::new();
        };
        let mut paths: Vec<String> = dir
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("event"))
            .map(|e| e.path().to_string_lossy().into_owned())
            .collect();
        paths.sort_by(|a, b| {
            super::event_node_num(a)
                .cmp(&super::event_node_num(b))
                .then_with(|| a.cmp(b))
        });
        let mut out = Vec::new();
        for path in paths {
            let Ok(file) = std::fs::File::open(&path) else {
                continue;
            };
            let fd = file.as_raw_fd();
            let mut ev_bits = [0u8; 4];
            let mut keys = [0u8; 96];
            if unsafe { libc::ioctl(fd, EVIOCGBIT_EV, ev_bits.as_mut_ptr()) } < 0
                || unsafe { libc::ioctl(fd, EVIOCGBIT_KEY, keys.as_mut_ptr()) } < 0
            {
                continue;
            }
            let has_ev = |ev: u8| ev_bits[usize::from(ev / 8)] & (1 << (ev % 8)) != 0;
            let has_key = |code: u16| keys[usize::from(code / 8)] & (1 << (code % 8)) != 0;
            // Skip gamepads (BTN_SOUTH).
            if has_key(BTN_SOUTH) {
                continue;
            }
            let is_kb = has_ev(1) && has_key(30) && has_key(28); // KEY_A (30) + KEY_ENTER (28)
            let is_mouse = has_ev(2) && has_key(0x110); // EV_REL (2) + BTN_LEFT (0x110)
            if !is_kb && !is_mouse {
                continue;
            }
            let mut id = [0u16; 4];
            let (bustype, vendor, product) =
                if unsafe { libc::ioctl(fd, EVIOCGID, id.as_mut_ptr()) } >= 0 {
                    (id[0], id[1], id[2])
                } else {
                    (0, 0, 0)
                };
            let label = read_ioctl_str(fd, EVIOCGNAME);
            if crate::input_hub::linux_raw::is_steam_virtual_kbm(bustype, vendor, product, &label) {
                continue;
            }
            let phys = read_ioctl_str(fd, EVIOCGPHYS);
            let uniq = read_ioctl_str(fd, EVIOCGUNIQ);
            let key_seed = if !uniq.is_empty() {
                uniq.as_str()
            } else if !phys.is_empty() {
                phys.as_str()
            } else {
                path.as_str()
            };
            let (kb_key, ms_key) =
                crate::input_hub::linux_raw::kbm_device_keys(key_seed, is_kb, is_mouse);
            if let Some(key) = kb_key {
                out.push(KbmDeviceInfo {
                    key,
                    token: format!("kb:{key:016x}"),
                    kind: KbmKind::Keyboard,
                    label: if label.is_empty() {
                        format!("Keyboard ({path})")
                    } else {
                        label.clone()
                    },
                    badge: if phys.contains("usb") {
                        "USB".into()
                    } else {
                        "evdev".into()
                    },
                    active: false,
                    last_activity: String::new(),
                });
            }
            if let Some(mkey) = ms_key {
                out.push(KbmDeviceInfo {
                    key: mkey,
                    token: format!("mouse:{mkey:016x}"),
                    kind: KbmKind::Mouse,
                    label: if label.is_empty() {
                        format!("Mouse ({path})")
                    } else {
                        label
                    },
                    badge: if phys.contains("usb") {
                        "USB".into()
                    } else {
                        "evdev".into()
                    },
                    active: false,
                    last_activity: String::new(),
                });
            }
        }
        out
    }

    #[derive(Default)]
    struct KbmListCache {
        entries: Vec<KbmDeviceInfo>,
        cached_gen: u64,
        updated_at: Option<std::time::Instant>,
        in_flight: bool,
        wake: Option<Box<dyn FnOnce() + Send>>,
    }

    /// Enumerates physical keyboards and mice visible in `/dev/input/event*` for Input Stage
    /// without blocking the caller: returns the cached snapshot immediately and refreshes on
    /// a background thread when uninitialized, stale, or after an evdev hotplug event.
    pub fn list_kbm_devices_with_wake(
        wake: Option<Box<dyn FnOnce() + Send>>,
    ) -> Vec<KbmDeviceInfo> {
        static CACHE: std::sync::OnceLock<Mutex<KbmListCache>> = std::sync::OnceLock::new();
        let cache = CACHE.get_or_init(|| Mutex::new(KbmListCache::default()));
        let cur_gen = crate::input_hub::linux_raw::hotplug_gen();
        let ttl = if crate::input_hub::linux_raw::is_inotify_active() {
            std::time::Duration::from_secs(15)
        } else {
            std::time::Duration::from_secs(4)
        };
        let (mut out, spawn) = {
            let mut guard = cache.lock();
            let stale = guard
                .updated_at
                .is_none_or(|at| guard.cached_gen != cur_gen || at.elapsed() >= ttl);
            let mut should_spawn = false;
            if stale {
                if wake.is_some() && guard.wake.is_none() {
                    guard.wake = wake;
                }
                if !guard.in_flight {
                    guard.in_flight = true;
                    should_spawn = true;
                }
            }
            (guard.entries.clone(), should_spawn)
        };
        if spawn
            && std::thread::Builder::new()
                .name("peerparty-kbm-enum".into())
                .spawn(move || {
                    let mut any_changed = false;
                    for attempt in 0..4 {
                        let gen_before = crate::input_hub::linux_raw::hotplug_gen();
                        let fresh = enumerate_kbm_devices();
                        let gen_after = crate::input_hub::linux_raw::hotplug_gen();
                        let (done, wake_cb) = {
                            let mut guard = cache.lock();
                            let changed = guard.entries != fresh || guard.updated_at.is_none();
                            any_changed |= changed;
                            guard.entries = fresh;
                            guard.cached_gen = gen_before;
                            guard.updated_at = Some(std::time::Instant::now());
                            if gen_after != gen_before && attempt < 3 {
                                (false, None)
                            } else {
                                guard.in_flight = false;
                                let cb = if any_changed || gen_after != gen_before {
                                    guard.wake.take()
                                } else {
                                    None
                                };
                                guard.wake = None;
                                (true, cb)
                            }
                        };
                        if done {
                            if let Some(w) = wake_cb {
                                w();
                            }
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(50));
                    }
                })
                .is_err()
        {
            let mut guard = cache.lock();
            guard.in_flight = false;
            guard.wake = None;
        }
        for d in &mut out {
            let (active, last_activity) = crate::input_hub::linux_raw::activity_for(d.key);
            d.active = active;
            d.last_activity = last_activity;
        }
        out
    }

    pub fn list_kbm_devices() -> Vec<KbmDeviceInfo> {
        list_kbm_devices_with_wake(None)
    }

    /// Opens every gamepad in `/dev/input` not read yet, each read on one of `threads`.
    pub(crate) fn scan(list: &Arc<Mutex<Vec<Hid>>>, threads: &Arc<Threads>) {
        let Ok(dir) = std::fs::read_dir("/dev/input") else {
            return;
        };
        let mut paths: Vec<String> = dir
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("event"))
            .map(|e| e.path().to_string_lossy().into_owned())
            .collect();
        paths.sort_by(|a, b| {
            super::event_node_num(a)
                .cmp(&super::event_node_num(b))
                .then_with(|| a.cmp(b))
        });

        let mut physical = Vec::new();
        let mut virtual_xbox = Vec::new();
        for path in paths {
            if threads.stopping() {
                return;
            }
            if list
                .lock()
                .iter()
                .any(|h| h.alive.load(Ordering::Acquire) && h.path == path)
            {
                continue;
            }
            #[cfg(target_os = "linux")]
            if crate::steamdeck_hid::is_steam_companion_path(&path) {
                continue;
            }
            if NON_GAMEPADS.lock().iter().any(|p| p == &path) {
                continue;
            }
            let Some(probed) = probe(path) else { continue };
            if super::is_virtual_xbox_pad(probed.bus, &probed.product) {
                virtual_xbox.push(probed);
            } else {
                physical.push(probed);
            }
        }

        // 1. Open newly discovered physical (non-virtual) pads first so virtual-pad
        //    deduplication sees them immediately regardless of `/dev/input/eventN` order.
        for probed in physical {
            if threads.stopping() {
                return;
            }
            open(list, threads, probed);
        }

        // 2. Open the direct Steam Deck `hidraw` reader first (if Deck hardware is present)
        //    so `plan_virtual_pads` sees `has_hidraw_deck = true` on the very first pass and
        //    suppresses redundant Steam Input `28de:11ff` virtual mirrors immediately.
        #[cfg(target_os = "linux")]
        crate::steamdeck_hid::scan(list, threads);

        // 2b. Attach Steam Input's lowest-index Deck virtual pad (`28de:11ff`, pad 0) as an
        //     internal companion to `steamdeck_hid` (not a separate seat!) so custom Steam
        //     Input mappings and Deck vibration (`FF_RUMBLE`) work seamlessly whenever Steam
        //     Input Gamepad Mode is active, while `hidraw` guarantees zero-downtime fallback.
        #[cfg(target_os = "linux")]
        if crate::steamdeck_hid::needs_steam_companion() {
            let best_idx = virtual_xbox
                .iter()
                .enumerate()
                .filter(|(_, p)| {
                    p.vid == crate::steamdeck_hid::VALVE_VID
                        && p.pid == crate::steamdeck_hid::STEAM_VIRTUAL_PID
                })
                .min_by(|(_, a), (_, b)| {
                    super::virtual_xbox_pad_index(&a.product)
                        .unwrap_or(u32::MAX)
                        .cmp(&super::virtual_xbox_pad_index(&b.product).unwrap_or(u32::MAX))
                        .then_with(|| {
                            super::event_node_num(&a.path)
                                .unwrap_or(u32::MAX)
                                .cmp(&super::event_node_num(&b.path).unwrap_or(u32::MAX))
                        })
                        .then_with(|| a.path.cmp(&b.path))
                })
                .map(|(idx, _)| idx);
            if let Some(idx) = best_idx {
                let companion = virtual_xbox.remove(idx);
                attach_deck_steam_companion(list, threads, companion);
            }
        }

        // 3. Reconcile Steam Input virtual Xbox 360 pads (`BUS_VIRTUAL = 0x06`) against
        //    live physical pads: evict any previously opened virtual pads that became
        //    redundant when a physical pad arrived, and open only non-redundant new ones.
        #[cfg(target_os = "linux")]
        let has_deck_hw = crate::steamdeck_hid::has_deck_hardware();
        #[cfg(not(target_os = "linux"))]
        let has_deck_hw = false;
        #[cfg(target_os = "linux")]
        let has_steam_companion = crate::steamdeck_hid::has_steam_companion();
        #[cfg(not(target_os = "linux"))]
        let has_steam_companion = false;

        let plan = {
            let mut guard = list.lock();
            let existing: Vec<super::PadSummary> = guard
                .iter()
                .filter(|h| h.alive.load(Ordering::Acquire))
                .map(|h| super::PadSummary {
                    path: h.path.clone(),
                    bus: h.bus,
                    vid: h.vid,
                    pid: h.pid,
                    product: h.product.clone(),
                })
                .collect();
            let new_virtual: Vec<super::PadSummary> = virtual_xbox
                .iter()
                .map(|p| super::PadSummary {
                    path: p.path.clone(),
                    bus: p.bus,
                    vid: p.vid,
                    pid: p.pid,
                    product: p.product.clone(),
                })
                .collect();
            let plan =
                super::plan_virtual_pads(&existing, &new_virtual, has_deck_hw, has_steam_companion);
            if !plan.evict_paths.is_empty() {
                guard.retain(|h| {
                    if plan.evict_paths.iter().any(|p| p == &h.path) {
                        h.alive.store(false, Ordering::Release);
                        false
                    } else {
                        true
                    }
                });
            }
            plan
        };

        for probed in virtual_xbox {
            if threads.stopping() {
                return;
            }
            if plan.open_paths.iter().any(|p| p == &probed.path) {
                open(list, threads, probed);
            }
        }
    }

    /// Clears the negative non-gamepad cache (called on explicit `request_rescan()`).
    #[cfg(target_os = "linux")]
    pub(crate) fn clear_non_gamepads() {
        NON_GAMEPADS.lock().clear();
    }

    /// Watches `/dev/input` with Linux `inotify` (`IN_CREATE | IN_ATTRIB | IN_MOVED_TO`)
    /// so USB and Bluetooth controllers waking from sleep trigger an immediate rescan
    /// instead of waiting for the periodic fallback timer.
    #[cfg(target_os = "linux")]
    pub(crate) fn watch_hotplug(
        dirty: Arc<AtomicBool>,
        active: Arc<AtomicBool>,
        threads: &Arc<Threads>,
    ) {
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if fd < 0 {
            return;
        }
        let wd = unsafe {
            libc::inotify_add_watch(
                fd,
                c"/dev/input".as_ptr(),
                libc::IN_CREATE | libc::IN_ATTRIB | libc::IN_MOVED_TO,
            )
        };
        if wd < 0 {
            unsafe { libc::close(fd) };
            return;
        }
        active.store(true, Ordering::Release);
        let active_flag = active.clone();
        let stop = threads.clone();
        let started = threads.spawn("peerparty-pad-hotplug", move || {
            let mut buf = [0u8; 4096];
            let hdr_size = std::mem::size_of::<libc::inotify_event>();
            let mut watch_removed = false;
            let mut acl_retry_at: Option<std::time::Instant> = None;
            while !stop.stopping() && !watch_removed {
                if acl_retry_at.is_some_and(|at| std::time::Instant::now() >= at) {
                    acl_retry_at = None;
                    dirty.store(true, Ordering::Release);
                }
                let wait_ms = match acl_retry_at {
                    Some(at) => {
                        let rem = at.saturating_duration_since(std::time::Instant::now());
                        let ms = (rem.as_nanos().saturating_add(999_999) / 1_000_000) as i32;
                        ms.clamp(1, POLL_MS)
                    }
                    None => POLL_MS,
                };
                let mut pfd = libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                };
                match unsafe { libc::poll(&mut pfd, 1, wait_ms) } {
                    0 => continue,
                    n if n < 0
                        && std::io::Error::last_os_error().kind()
                            == std::io::ErrorKind::Interrupted =>
                    {
                        continue;
                    }
                    n if n < 0 => break,
                    _ => {}
                }
                if pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                    break;
                }
                let mut saw_event_node = false;
                loop {
                    let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
                    if n <= 0 {
                        break;
                    }
                    let mut off = 0usize;
                    let total = n as usize;
                    while off + hdr_size <= total {
                        let ev = unsafe {
                            std::ptr::read_unaligned(
                                buf.as_ptr().add(off).cast::<libc::inotify_event>(),
                            )
                        };
                        let name_len = ev.len as usize;
                        let next = off.saturating_add(hdr_size).saturating_add(name_len);
                        if next > total {
                            break;
                        }
                        if ev.mask & libc::IN_Q_OVERFLOW != 0 {
                            saw_event_node = true;
                        }
                        if ev.mask & libc::IN_IGNORED != 0 {
                            watch_removed = true;
                            break;
                        }
                        if name_len > 0 {
                            let raw = &buf[off + hdr_size..off + hdr_size + name_len];
                            let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
                            if let Ok(name) = std::str::from_utf8(&raw[..end])
                                && super::is_event_node_name(name)
                            {
                                saw_event_node = true;
                            }
                        }
                        off = next;
                    }
                }
                if saw_event_node {
                    NON_GAMEPADS.lock().clear();
                    // Brief settle so udev/logind finishes applying session ACLs on fast USB
                    // devices, plus a single non-blocking 180 ms follow-up retry for slower
                    // Bluetooth reconnects whose ACLs arrive after IN_CREATE.
                    std::thread::sleep(std::time::Duration::from_millis(35));
                    dirty.store(true, Ordering::Release);
                    acl_retry_at =
                        Some(std::time::Instant::now() + std::time::Duration::from_millis(180));
                }
            }
            active_flag.store(false, Ordering::Release);
            unsafe { libc::close(fd) };
        });
        if !started {
            active.store(false, Ordering::Release);
            unsafe { libc::close(fd) };
        }
    }

    struct ProbedPad {
        file: std::fs::File,
        path: String,
        keys: [u8; 96],
        bus: u16,
        vid: u16,
        pid: u16,
        product: String,
        phys: String,
        uniq: String,
    }

    fn probe(path: String) -> Option<ProbedPad> {
        let file = std::fs::File::open(&path).ok()?;
        let fd = file.as_raw_fd();
        let mut keys = [0u8; 96];
        if unsafe { libc::ioctl(fd, EVIOCGBIT_KEY, keys.as_mut_ptr()) } < 0 {
            return None;
        }
        let has = |code: u16| keys[usize::from(code / 8)] & (1 << (code % 8)) != 0;
        // Gamepads only (a keyboard or mouse has no BTN_SOUTH).
        if !has(BTN_SOUTH) {
            let mut cache = NON_GAMEPADS.lock();
            if cache.len() < 128 && !cache.iter().any(|p| p == &path) {
                cache.push(path);
            }
            return None;
        }
        let mut id = [0u16; 4];
        if unsafe { libc::ioctl(fd, EVIOCGID, id.as_mut_ptr()) } < 0 {
            return None;
        }
        let (bus, vid, pid) = (id[0], id[1], id[2]);
        let product = read_ioctl_str(fd, EVIOCGNAME);
        let phys = read_ioctl_str(fd, EVIOCGPHYS);
        let uniq = read_ioctl_str(fd, EVIOCGUNIQ);
        Some(ProbedPad {
            file,
            path,
            keys,
            bus,
            vid,
            pid,
            product,
            phys,
            uniq,
        })
    }

    fn open(list: &Arc<Mutex<Vec<Hid>>>, threads: &Arc<Threads>, probed: ProbedPad) {
        let ProbedPad {
            mut file,
            path,
            keys,
            bus,
            vid,
            pid,
            product,
            phys,
            uniq,
        } = probed;
        let fd = file.as_raw_fd();
        // Skip duplicate kernel hid-steam evdev 28de:1205 when direct hidraw reader owns it.
        if bus != 0x06
            && vid == crate::steamdeck_hid::VALVE_VID
            && pid == crate::steamdeck_hid::STEAM_DECK_PID
            && list.lock().iter().any(|h| {
                h.alive.load(Ordering::Acquire)
                    && h.path.starts_with(crate::steamdeck_hid::HIDRAW_PATH_PREFIX)
            })
        {
            return;
        }
        let serial_key = if !uniq.is_empty() {
            fnv1a64(uniq.as_bytes())
        } else {
            0
        };
        let inst_key = if !phys.is_empty() {
            fnv1a64(phys.as_bytes())
        } else {
            fnv1a64(path.as_bytes())
        };
        let kind = classify_kind(&product, &keys);
        let style = style_of(vid);
        let xbox_labels = super::uses_xbox_labels(bus, vid, &product);

        let range = |axis: u16| {
            let mut info = [0i32; 6];
            (unsafe { libc::ioctl(fd, eviocgabs(axis), info.as_mut_ptr()) } >= 0
                && info[2] > info[1])
                .then_some((
                    AbsRange {
                        min: info[1],
                        max: info[2],
                    },
                    info[0],
                ))
        };
        let default = Ranges::default();
        let ax_x = range(super::ABS_X);
        let ax_y = range(super::ABS_Y);
        let ax_rx = range(super::ABS_RX);
        let ax_ry = range(super::ABS_RY);
        let ax_z = range(super::ABS_Z);
        let ax_rz = range(super::ABS_RZ);
        let ax_hatx = range(super::ABS_HAT0X);
        let ax_haty = range(super::ABS_HAT0Y);
        let ranges = Ranges {
            x: ax_x.map_or(default.x, |r| r.0),
            y: ax_y.map_or(default.y, |r| r.0),
            rx: ax_rx.map_or(default.rx, |r| r.0),
            ry: ax_ry.map_or(default.ry, |r| r.0),
            z: ax_z.map_or(default.z, |r| r.0),
            rz: ax_rz.map_or(default.rz, |r| r.0),
        };
        // Seed initial translator state from live EVIOCGKEY + EVIOCGABS values (including
        // digital D-pad buttons 0x220..=0x223 and HAT0 axes).
        let mut init_t = Translate::with_xbox_labels(ranges, xbox_labels);
        let mut live_keys = [0u8; 96];
        if unsafe { libc::ioctl(fd, EVIOCGKEY, live_keys.as_mut_ptr()) } >= 0 {
            for code in (0x130u16..=0x13e).chain(0x220u16..=0x223) {
                if live_keys[usize::from(code / 8)] & (1 << (code % 8)) != 0 {
                    init_t.apply(super::Event {
                        kind: super::EV_KEY,
                        code,
                        value: 1,
                    });
                }
            }
        }
        for (code, val) in [
            (super::ABS_X, ax_x.map(|r| r.1)),
            (super::ABS_Y, ax_y.map(|r| r.1)),
            (super::ABS_RX, ax_rx.map(|r| r.1)),
            (super::ABS_RY, ax_ry.map(|r| r.1)),
            (super::ABS_Z, ax_z.map(|r| r.1)),
            (super::ABS_RZ, ax_rz.map(|r| r.1)),
            (super::ABS_HAT0X, ax_hatx.map(|r| r.1)),
            (super::ABS_HAT0Y, ax_haty.map(|r| r.1)),
        ] {
            if let Some(v) = val {
                init_t.apply(super::Event {
                    kind: super::EV_ABS,
                    code,
                    value: v,
                });
            }
        }
        let state = Arc::new(Mutex::new(init_t.state()));
        let alive = Arc::new(AtomicBool::new(true));
        #[cfg(target_os = "linux")]
        let ff = {
            use std::os::unix::fs::OpenOptionsExt;
            let mut ev_bits = [0u8; 4];
            let has_ev_ff = unsafe { libc::ioctl(fd, EVIOCGBIT_EV, ev_bits.as_mut_ptr()) } >= 0
                && ev_bits[usize::from(super::EV_FF / 8)] & (1 << (super::EV_FF % 8)) != 0;
            let mut ff_bits = [0u8; 16];
            let has_rumble = has_ev_ff
                && unsafe { libc::ioctl(fd, EVIOCGBIT_FF, ff_bits.as_mut_ptr()) } >= 0
                && ff_bits[usize::from(super::FF_RUMBLE / 8)] & (1 << (super::FF_RUMBLE % 8)) != 0;
            if has_rumble {
                std::fs::OpenOptions::new()
                    .write(true)
                    .custom_flags(libc::O_NONBLOCK)
                    .open(&path)
                    .ok()
                    .map(|f| {
                        Arc::new(Mutex::new(FfHandle {
                            file: f,
                            effect_id: -1,
                            last_at: None,
                            disabled: false,
                        }))
                    })
            } else {
                None
            }
        };
        {
            let mut guard = list.lock();
            guard.push(Hid {
                path,
                bus,
                vid,
                pid,
                name: Arc::from(format!("HID {vid:04x}:{pid:04x}")),
                product,
                style,
                kind,
                state: state.clone(),
                alive: alive.clone(),
                #[cfg(target_os = "linux")]
                ff,
                home: true,
                stick: 0,
                serial_key,
                inst_key,
            });
        }
        let (stop, reader_alive) = (threads.clone(), alive.clone());
        let read = move || {
            let alive = reader_alive;
            let mut t = init_t;
            let mut buf = [0u8; EVENT_SIZE * 64];
            // Reads end when the device goes (unplugged, or its access taken away), when
            // evicted by a matching physical pad, or when the pads are dropped: a quiet
            // device is waited on in short `poll`s.
            while !stop.stopping() && alive.load(Ordering::Acquire) {
                let mut ready = libc::pollfd {
                    fd: file.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                match unsafe { libc::poll(&mut ready, 1, POLL_MS) } {
                    0 => continue,
                    n if n < 0
                        && std::io::Error::last_os_error().kind()
                            == std::io::ErrorKind::Interrupted =>
                    {
                        continue;
                    }
                    n if n < 0 => break,
                    _ => {}
                }
                if ready.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                    break;
                }
                let n = match super::classify_evdev_read(file.read(&mut buf)) {
                    super::EvdevReadStep::Data(n) => n,
                    super::EvdevReadStep::Retry => continue,
                    super::EvdevReadStep::Stop => break,
                };
                for e in events(&buf[..n]) {
                    if let Some(s) = t.apply(e) {
                        super::publish_state(&state, s);
                    }
                }
            }
            // Clear any held buttons/axes before marking dead so sleep/wake or sudden
            // disconnects never leave a ghost button stuck in the UI or overlay.
            super::publish_state(&state, crate::pad::State::default());
            alive.store(false, Ordering::Release);
        };
        if !threads.spawn("peerparty-pad-evdev", read) {
            // Stopping, or no thread: the device (closed with the unrun reader) isn't read.
            list.lock().retain(|e| !Arc::ptr_eq(&e.alive, &alive));
        }
    }

    /// Attaches Steam Input's Deck virtual Xbox 360 pad (`28de:11ff`, pad 0) internally to
    /// the direct `steamdeck_hid` Deck controller: wires its `FF_RUMBLE` handle onto the
    /// Deck's `Hid` entry (restoring native Deck haptics/vibration) and feeds live Steam
    /// Input events through `DeckInputBlender` so custom Steam Input mappings work whenever
    /// Gamepad Mode is active while `hidraw` stays ready as an instant fallback.
    #[cfg(target_os = "linux")]
    fn attach_deck_steam_companion(
        list: &Arc<Mutex<Vec<Hid>>>,
        threads: &Arc<Threads>,
        probed: ProbedPad,
    ) {
        use std::os::unix::fs::OpenOptionsExt;

        let ProbedPad {
            mut file,
            path,
            bus,
            vid,
            product,
            ..
        } = probed;
        let Some((blender, state, deck_alive)) = crate::steamdeck_hid::claim_steam_companion(&path)
        else {
            return;
        };

        let fd = file.as_raw_fd();
        let xbox_labels = super::uses_xbox_labels(bus, vid, &product);
        let range = |axis: u16| {
            let mut info = [0i32; 6];
            (unsafe { libc::ioctl(fd, eviocgabs(axis), info.as_mut_ptr()) } >= 0
                && info[2] > info[1])
                .then_some(AbsRange {
                    min: info[1],
                    max: info[2],
                })
        };
        let default = Ranges::default();
        let ranges = Ranges {
            x: range(super::ABS_X).unwrap_or(default.x),
            y: range(super::ABS_Y).unwrap_or(default.y),
            rx: range(super::ABS_RX).unwrap_or(default.rx),
            ry: range(super::ABS_RY).unwrap_or(default.ry),
            z: range(super::ABS_Z).unwrap_or(default.z),
            rz: range(super::ABS_RZ).unwrap_or(default.rz),
        };

        let mut ev_bits = [0u8; 4];
        let has_ev_ff = unsafe { libc::ioctl(fd, EVIOCGBIT_EV, ev_bits.as_mut_ptr()) } >= 0
            && ev_bits[usize::from(super::EV_FF / 8)] & (1 << (super::EV_FF % 8)) != 0;
        let mut ff_bits = [0u8; 16];
        let has_rumble = has_ev_ff
            && unsafe { libc::ioctl(fd, EVIOCGBIT_FF, ff_bits.as_mut_ptr()) } >= 0
            && ff_bits[usize::from(super::FF_RUMBLE / 8)] & (1 << (super::FF_RUMBLE % 8)) != 0;
        let ff = if has_rumble {
            std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&path)
                .ok()
                .map(|f| {
                    Arc::new(Mutex::new(FfHandle {
                        file: f,
                        effect_id: -1,
                        last_at: None,
                        disabled: false,
                    }))
                })
        } else {
            None
        };
        let has_ff = ff.is_some();
        // Attach FF_RUMBLE before spawning the reader thread so an immediate exit
        // (and its release_steam_companion call) cannot race ahead and leave a
        // disconnected evdev fd stuck on deck.ff.
        if let Some(ff_handle) = ff {
            let mut guard = list.lock();
            if let Some(deck) = guard
                .iter_mut()
                .find(|h| h.alive.load(Ordering::Acquire) && Arc::ptr_eq(&h.alive, &deck_alive))
            {
                deck.ff = Some(ff_handle);
            }
        }
        let init_t = Translate::with_xbox_labels(ranges, xbox_labels);
        let stop = threads.clone();
        let vpath = path.clone();
        let read = move || {
            let mut t = init_t;
            let mut buf = [0u8; EVENT_SIZE * 64];
            while !stop.stopping() && deck_alive.load(Ordering::Acquire) {
                let mut ready = libc::pollfd {
                    fd: file.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                match unsafe { libc::poll(&mut ready, 1, POLL_MS) } {
                    0 => continue,
                    n if n < 0
                        && std::io::Error::last_os_error().kind()
                            == std::io::ErrorKind::Interrupted =>
                    {
                        continue;
                    }
                    n if n < 0 => break,
                    _ => {}
                }
                if ready.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                    break;
                }
                let n = match super::classify_evdev_read(file.read(&mut buf)) {
                    super::EvdevReadStep::Data(n) => n,
                    super::EvdevReadStep::Retry => continue,
                    super::EvdevReadStep::Stop => break,
                };
                for e in events(&buf[..n]) {
                    if let Some(s) = t.apply(e) {
                        let out = blender.lock().on_steam(s);
                        super::publish_state(&state, out);
                    }
                }
            }
            crate::steamdeck_hid::release_steam_companion(&vpath);
        };
        if !threads.spawn("peerparty-deck-steam-input", read) {
            crate::steamdeck_hid::release_steam_companion(&path);
            return;
        }
        peerparty_launcher_rt::logging::shell_note(&format!(
            "steamdeck_hid: attached Steam Input companion {path} ({product:?}, rumble={has_ff})"
        ));
    }
}

/// Outcome of a single non-blocking `evdev` `read()` call.
#[cfg(any(unix, test))]
#[derive(Debug, PartialEq, Eq)]
enum EvdevReadStep {
    Data(usize),
    Retry,
    Stop,
}

#[cfg(any(unix, test))]
fn classify_evdev_read(res: std::io::Result<usize>) -> EvdevReadStep {
    match res {
        Ok(0) => EvdevReadStep::Stop,
        Ok(n) => EvdevReadStep::Data(n),
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
            ) =>
        {
            EvdevReadStep::Retry
        }
        Err(_) => EvdevReadStep::Stop,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(kind: u16, code: u16, value: i32) -> Vec<u8> {
        let mut v = vec![0u8; EVENT_SIZE - 8];
        v.extend_from_slice(&kind.to_ne_bytes());
        v.extend_from_slice(&code.to_ne_bytes());
        v.extend_from_slice(&value.to_ne_bytes());
        v
    }

    #[test]
    fn events_come_out_of_a_read_whole() {
        let mut buf = raw(EV_KEY, 0x130, 1);
        buf.extend(raw(EV_SYN, SYN_REPORT, 0));
        buf.extend_from_slice(&[1, 2, 3]);
        let got: Vec<Event> = events(&buf).collect();
        assert_eq!(
            got,
            [
                Event {
                    kind: EV_KEY,
                    code: 0x130,
                    value: 1
                },
                Event {
                    kind: EV_SYN,
                    code: SYN_REPORT,
                    value: 0
                }
            ]
        );
    }

    /// Buttons, the hat and the stick into the layout, handed out at each report.
    #[test]
    fn a_packet_becomes_the_layouts_state() {
        let mut t = Translate::new(Ranges::default());
        let feed = |t: &mut Translate, kind, code, value| t.apply(Event { kind, code, value });
        assert!(
            feed(&mut t, EV_KEY, 0x130, 1).is_none(),
            "nothing until the report"
        );
        feed(&mut t, EV_KEY, 0x13c, 1);
        feed(&mut t, EV_ABS, ABS_HAT0X, 1);
        feed(&mut t, EV_ABS, ABS_HAT0Y, -1);
        let s = feed(&mut t, EV_SYN, SYN_REPORT, 0).unwrap();
        assert_eq!(s.buttons, SOUTH | HOME | RIGHT | UP);
        // Autorepeat is still down; release lets go.
        feed(&mut t, EV_KEY, 0x130, 2);
        feed(&mut t, EV_KEY, 0x13c, 0);
        feed(&mut t, EV_ABS, ABS_HAT0X, 0);
        feed(&mut t, EV_ABS, ABS_HAT0Y, 0);
        assert_eq!(feed(&mut t, EV_SYN, SYN_REPORT, 0).unwrap().buttons, SOUTH);
        // The stick: evdev's down is the layout's down (negative), folding into the d-pad.
        feed(&mut t, EV_ABS, ABS_Y, 32767);
        let s = feed(&mut t, EV_SYN, SYN_REPORT, 0).unwrap();
        assert!(s.ly < -0.99 && s.with_stick() & DOWN != 0, "{s:?}");
        // Keys that aren't the layout's are ignored.
        feed(&mut t, EV_KEY, 0x13f, 1);
        assert_eq!(feed(&mut t, EV_SYN, SYN_REPORT, 0).unwrap().buttons, SOUTH);
        // The right stick (up positive), the triggers' travel, the stick clicks.
        feed(&mut t, EV_ABS, ABS_RX, 32767);
        feed(&mut t, EV_ABS, ABS_RY, -32768);
        feed(&mut t, EV_ABS, ABS_Z, 255);
        feed(&mut t, EV_KEY, 0x13e, 1);
        let s = feed(&mut t, EV_SYN, SYN_REPORT, 0).unwrap();
        assert!(
            s.rx > 0.99 && s.ry > 0.99 && s.lt > 0.99 && s.rt == 0.0,
            "{s:?}"
        );
        assert_eq!(s.buttons, SOUTH | RSTICK);
        // A pad whose triggers are buttons.
        feed(&mut t, EV_KEY, BTN_TR2, 1);
        assert_eq!(feed(&mut t, EV_SYN, SYN_REPORT, 0).unwrap().rt, 1.0);
    }

    /// After the kernel dropped events, nothing stays held whose release may be lost.
    #[test]
    fn dropped_events_start_again_from_rest() {
        let mut t = Translate::new(Ranges::default());
        t.apply(Event {
            kind: EV_KEY,
            code: 0x131,
            value: 1,
        });
        t.apply(Event {
            kind: EV_SYN,
            code: SYN_REPORT,
            value: 0,
        });
        t.apply(Event {
            kind: EV_SYN,
            code: SYN_DROPPED,
            value: 0,
        });
        t.apply(Event {
            kind: EV_KEY,
            code: 0x130,
            value: 1,
        });
        assert_eq!(
            t.apply(Event {
                kind: EV_SYN,
                code: SYN_REPORT,
                value: 0
            })
            .unwrap()
            .buttons,
            0
        );
    }

    #[test]
    fn axes_follow_their_ranges() {
        let near = |a: f32, b: f32| (a - b).abs() < 0.01;
        let u8r = AbsRange { min: 0, max: 255 };
        assert!(near(u8r.unit(0), -1.0) && near(u8r.unit(255), 1.0) && near(u8r.unit(128), 0.0));
        let s16 = AbsRange {
            min: -32768,
            max: 32767,
        };
        assert!(
            near(s16.unit(0), 0.0) && near(s16.unit(-32768), -1.0) && near(s16.unit(99_999), 1.0)
        );
        assert_eq!(AbsRange { min: 5, max: 5 }.unit(5), 0.0);
        assert_eq!(
            (button(0x134), button(0x133), button(0x13b), button(0x999)),
            (Some(WEST), Some(NORTH), Some(START), None)
        );
        assert_eq!(
            (button_for(0x133, true), button_for(0x134, true)),
            (Some(WEST), Some(NORTH))
        );
        let mut xt = Translate::with_xbox_labels(Ranges::default(), true);
        xt.apply(Event {
            kind: EV_KEY,
            code: 0x133,
            value: 1,
        });
        assert_eq!(
            xt.apply(Event {
                kind: EV_SYN,
                code: SYN_REPORT,
                value: 0
            })
            .unwrap()
            .buttons,
            WEST
        );
        xt.apply(Event {
            kind: EV_KEY,
            code: 0x133,
            value: 0,
        });
        xt.apply(Event {
            kind: EV_KEY,
            code: 0x134,
            value: 1,
        });
        assert_eq!(
            xt.apply(Event {
                kind: EV_SYN,
                code: SYN_REPORT,
                value: 0
            })
            .unwrap()
            .buttons,
            NORTH
        );
        assert!(uses_xbox_labels(0x06, 0x28de, "Microsoft X-Box 360 pad 0"));
        assert!(uses_xbox_labels(
            0x03,
            0x045e,
            "Microsoft X-Box Series X pad"
        ));
        assert!(!uses_xbox_labels(
            0x03,
            0x28de,
            "Valve Software Steam Deck Controller"
        ));
        assert!(!uses_xbox_labels(
            0x05,
            0x054c,
            "DualSense Wireless Controller"
        ));
        assert!(!uses_xbox_labels(0x05, 0x057e, "Pro Controller"));
        assert!(!uses_xbox_labels(0x03, 0x2dc8, "8BitDo Pro 2"));
        assert!(is_event_node_name("event0"));
        assert!(is_event_node_name("event24"));
        assert!(!is_event_node_name("event"));
        assert!(!is_event_node_name("js0"));
        assert!(!is_event_node_name("mice"));
        assert!(!is_event_node_name("event0a"));
        assert_eq!(event_node_num("/dev/input/event2"), Some(2));
        assert_eq!(event_node_num("/dev/input/event10"), Some(10));
        assert!(event_node_num("/dev/input/event2") < event_node_num("/dev/input/event10"));
        assert_eq!(event_node_num("/dev/input/js0"), None);
        assert!(is_virtual_xbox_pad(0x06, "Microsoft X-Box 360 pad 0"));
        assert!(!is_virtual_xbox_pad(0x03, "Microsoft X-Box 360 pad 0"));
        assert!(!is_virtual_xbox_pad(
            0x06,
            "Valve Steam Deck Virtual Gamepad"
        ));
    }

    #[test]
    fn ff_rumble_abi_matches_linux_uapi() {
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(std::mem::size_of::<FfEffect>(), 48);
            assert_eq!(eviocsff_ioctl(), 0x4030_4580);
        }
        let eff = FfEffect::rumble(-1, 16, 0, 0x1800);
        assert_eq!(eff.kind, FF_RUMBLE);
        assert_eq!(eff.id, -1);
        assert_eq!(eff.replay.length, 16);
        assert_eq!(unsafe { eff.u.rumble.weak_magnitude }, 0x1800);
        assert_eq!(
            crate::pad::Haptic::from_u8(1),
            Some(crate::pad::Haptic::Tick)
        );
        assert_eq!(
            crate::pad::Haptic::from_u8(2),
            Some(crate::pad::Haptic::Launch)
        );
        assert_eq!(crate::pad::Haptic::from_u8(0), None);
        #[cfg(target_os = "linux")]
        {
            assert!(device::is_fatal_ff_errno(libc::ENODEV));
            assert!(device::is_fatal_ff_errno(libc::ENXIO));
            assert!(device::is_fatal_ff_errno(libc::EBADF));
            assert!(device::is_fatal_ff_errno(libc::EIO));
            assert!(device::is_fatal_ff_errno(libc::EACCES));
            assert!(device::is_fatal_ff_errno(libc::EPERM));
            assert!(device::is_fatal_ff_errno(libc::ENOTTY));
            assert!(device::is_fatal_ff_errno(libc::EOPNOTSUPP));
            assert!(!device::is_fatal_ff_errno(libc::EAGAIN));
            assert!(!device::is_fatal_ff_errno(libc::EINTR));
            assert!(!device::is_fatal_ff_errno(libc::EINVAL));
        }
    }

    fn pad(path: &str, bus: u16, vid: u16, pid: u16, product: &str) -> PadSummary {
        PadSummary {
            path: path.into(),
            bus,
            vid,
            pid,
            product: product.into(),
        }
    }

    fn vpad(path: &str, idx: u32) -> PadSummary {
        pad(
            path,
            0x06,
            crate::steamdeck_hid::VALVE_VID,
            crate::steamdeck_hid::STEAM_VIRTUAL_PID,
            &format!("Microsoft X-Box 360 pad {idx}"),
        )
    }

    #[test]
    fn steam_deck_with_one_external_dualsense_suppresses_virtual_mirror() {
        let dualsense = pad(
            "/dev/input/event15",
            0x05,
            0x054c,
            0x0df2,
            "DualSense Edge Wireless Controller",
        );
        let pad0 = vpad("/dev/input/event10", 0);
        let pad1 = vpad("/dev/input/event16", 1);

        assert_eq!(virtual_xbox_pad_index("Microsoft X-Box 360 pad 0"), Some(0));
        assert_eq!(virtual_xbox_pad_index("Microsoft X-Box 360 pad 1"), Some(1));
        assert_eq!(virtual_xbox_pad_index("Microsoft X-Box 360 pad"), None);
        assert!(is_external_physical_pad(0x05, 0x054c, 0x0df2));
        assert!(!is_external_physical_pad(0x03, 0x28de, 0x1205));
        assert!(!is_external_physical_pad(0x06, 0x28de, 0x11ff));

        // Simultaneous scan: physical opened first, then virtuals reconciled -> open pad 0 only.
        let plan = plan_virtual_pads(
            std::slice::from_ref(&dualsense),
            &[pad0.clone(), pad1.clone()],
            true,
            false,
        );
        assert_eq!(plan.open_paths, vec!["/dev/input/event10"]);
        assert!(plan.evict_paths.is_empty());

        // Physical-before-virtual hotplug: pad 0 + DualSense already open, pad 1 arrives -> suppressed.
        let plan = plan_virtual_pads(
            &[pad0.clone(), dualsense.clone()],
            std::slice::from_ref(&pad1),
            true,
            false,
        );
        assert!(plan.open_paths.is_empty());
        assert!(plan.evict_paths.is_empty());

        // Virtual-before-physical hotplug: pad 0 + pad 1 already open, DualSense arrives -> evict pad 1.
        let plan = plan_virtual_pads(
            &[pad0.clone(), pad1.clone(), dualsense.clone()],
            &[],
            true,
            false,
        );
        assert!(plan.open_paths.is_empty());
        assert_eq!(plan.evict_paths, vec!["/dev/input/event16"]);

        // Also works when virtual mirror reports 045e:028e instead of 28de:11ff.
        let pad1_ms = pad(
            "/dev/input/event17",
            0x06,
            0x045e,
            0x028e,
            "Microsoft X-Box 360 pad 1",
        );
        let plan = plan_virtual_pads(&[pad0, dualsense], &[pad1_ms], true, false);
        assert!(plan.open_paths.is_empty());
        assert!(plan.evict_paths.is_empty());
    }

    #[test]
    fn steam_deck_with_two_external_controllers_keeps_only_deck_virtual_pad() {
        let dualsense = pad(
            "/dev/input/event15",
            0x05,
            0x054c,
            0x0df2,
            "DualSense Edge Wireless Controller",
        );
        let switch_pro = pad("/dev/input/event16", 0x05, 0x057e, 0x2009, "Pro Controller");
        let pad0 = vpad("/dev/input/event10", 0);
        let pad1 = vpad("/dev/input/event11", 1);
        let pad2 = vpad("/dev/input/event12", 2);

        // All 3 mirrored by Steam Input -> keep pad 0 only (total 3 controllers: pad 0 + 2 physical).
        let plan = plan_virtual_pads(
            &[dualsense.clone(), switch_pro.clone()],
            &[pad0.clone(), pad1.clone(), pad2.clone()],
            true,
            false,
        );
        assert_eq!(plan.open_paths, vec!["/dev/input/event10"]);
        assert!(plan.evict_paths.is_empty());

        // Virtual-before-physical: all 3 virtuals open, then 2 physicals arrive -> evict pad 1 and pad 2.
        let plan = plan_virtual_pads(
            &[
                pad0.clone(),
                pad1.clone(),
                pad2,
                dualsense.clone(),
                switch_pro.clone(),
            ],
            &[],
            true,
            false,
        );
        assert!(plan.open_paths.is_empty());
        assert_eq!(
            plan.evict_paths,
            vec!["/dev/input/event11", "/dev/input/event12"]
        );

        // Only 1 of the 2 external pads uses Steam Input (pad 0 + pad 1) -> still keep pad 0, drop pad 1.
        let plan = plan_virtual_pads(
            &[dualsense.clone(), switch_pro.clone()],
            &[pad0.clone(), pad1],
            true,
            false,
        );
        assert_eq!(plan.open_paths, vec!["/dev/input/event10"]);
        assert!(plan.evict_paths.is_empty());

        // Neither external pad uses Steam Input (only Deck pad 0 exists) -> keep pad 0.
        let plan = plan_virtual_pads(&[dualsense, switch_pro], &[pad0], true, false);
        assert_eq!(plan.open_paths, vec!["/dev/input/event10"]);
        assert!(plan.evict_paths.is_empty());
    }

    #[test]
    fn desktop_linux_with_steam_input_suppresses_virtual_mirrors_without_hiding_standalone_virtuals()
     {
        let dualsense = pad(
            "/dev/input/event15",
            0x05,
            0x054c,
            0x0df2,
            "DualSense Wireless Controller",
        );
        let pad0 = vpad("/dev/input/event10", 0);
        let pad1 = vpad("/dev/input/event11", 1);

        // Physical-before-virtual: 1 DualSense + Steam Input pad 0 -> suppress pad 0 (1 controller total).
        let plan = plan_virtual_pads(
            std::slice::from_ref(&dualsense),
            std::slice::from_ref(&pad0),
            false,
            false,
        );
        assert!(plan.open_paths.is_empty());
        assert!(plan.evict_paths.is_empty());

        // Virtual-before-physical: pad 0 already open, DualSense arrives -> evict pad 0.
        let plan = plan_virtual_pads(&[pad0.clone(), dualsense.clone()], &[], false, false);
        assert!(plan.open_paths.is_empty());
        assert_eq!(plan.evict_paths, vec!["/dev/input/event10"]);

        // No physical pads, 1 standalone virtual pad (e.g. Remote Play) -> keep pad 0.
        let plan = plan_virtual_pads(&[], std::slice::from_ref(&pad0), false, false);
        assert_eq!(plan.open_paths, vec!["/dev/input/event10"]);
        assert!(plan.evict_paths.is_empty());

        // 1 physical DualSense + 2 virtual pads (1 mirror + 1 Remote Play) -> keep 1 virtual pad.
        let plan = plan_virtual_pads(&[dualsense], &[pad0, pad1], false, false);
        assert_eq!(plan.open_paths, vec!["/dev/input/event10"]);
        assert!(plan.evict_paths.is_empty());
    }

    #[test]
    fn steam_deck_builtin_only_and_hidraw_handoff_behavior() {
        let pad0 = vpad("/dev/input/event10", 0);
        let pad1 = vpad("/dev/input/event11", 1);
        let hidraw_deck = pad(
            "hidraw:/dev/hidraw3",
            0x03,
            0x28de,
            0x1205,
            "Valve Steam Deck Controller (HID)",
        );
        let dualsense = pad(
            "/dev/input/event15",
            0x05,
            0x054c,
            0x0df2,
            "DualSense Edge Wireless Controller",
        );

        // Steam Deck with ONLY built-in controller and no hidraw fallback -> keep pad 0.
        let plan = plan_virtual_pads(&[], std::slice::from_ref(&pad0), true, false);
        assert_eq!(plan.open_paths, vec!["/dev/input/event10"]);
        assert!(plan.evict_paths.is_empty());

        // Direct hidraw active + Steam Input 28de:11ff pad 0 arrives -> suppress pad 0 (hidraw owns Deck).
        let plan = plan_virtual_pads(
            std::slice::from_ref(&hidraw_deck),
            std::slice::from_ref(&pad0),
            true,
            false,
        );
        assert!(plan.open_paths.is_empty());
        assert!(plan.evict_paths.is_empty());

        // Direct hidraw + external DualSense + 2 Steam Input virtual mirrors -> suppress both mirrors.
        let plan = plan_virtual_pads(
            &[hidraw_deck.clone(), dualsense.clone()],
            &[pad0.clone(), pad1],
            true,
            false,
        );
        assert!(plan.open_paths.is_empty());
        assert!(plan.evict_paths.is_empty());

        // If pad 0 was opened before hidraw arrived, evict pad 0 once hidraw is active.
        let plan = plan_virtual_pads(&[pad0, hidraw_deck.clone()], &[], true, false);
        assert!(plan.open_paths.is_empty());
        assert_eq!(plan.evict_paths, vec!["/dev/input/event10"]);

        // Active hidraw + external DualSense + non-Steam 045e:028e virtual mirror -> suppress mirror.
        let non_steam_vpad = pad(
            "/dev/input/event16",
            0x06,
            0x045e,
            0x028e,
            "Microsoft X-Box 360 pad 0",
        );
        let plan = plan_virtual_pads(&[hidraw_deck, dualsense], &[non_steam_vpad], true, false);
        assert!(plan.open_paths.is_empty());
        assert!(plan.evict_paths.is_empty());
    }

    #[test]
    fn steam_deck_with_attached_companion_keeps_extra_virtual_pads_and_suppresses_external_mirrors()
    {
        let hidraw_deck = pad(
            "hidraw:/dev/hidraw3",
            0x03,
            0x28de,
            0x1205,
            "Valve Steam Deck Controller (HID)",
        );
        let dualsense = pad(
            "/dev/input/event15",
            0x05,
            0x054c,
            0x0df2,
            "DualSense Edge Wireless Controller",
        );
        let pad1 = vpad("/dev/input/event11", 1);
        let pad2 = vpad("/dev/input/event12", 2);

        // Deck hidraw + attached companion (pad 0 already excluded from virtual list) + Remote Play pad 1
        // -> must open pad 1 rather than double-counting hidraw_deck and dropping it.
        let plan = plan_virtual_pads(
            std::slice::from_ref(&hidraw_deck),
            std::slice::from_ref(&pad1),
            true,
            true,
        );
        assert_eq!(plan.open_paths, vec!["/dev/input/event11"]);
        assert!(plan.evict_paths.is_empty());

        // Deck hidraw + attached companion + external DualSense + DualSense mirror (pad 1) -> suppress pad 1.
        let plan = plan_virtual_pads(
            &[hidraw_deck.clone(), dualsense.clone()],
            std::slice::from_ref(&pad1),
            true,
            true,
        );
        assert!(plan.open_paths.is_empty());
        assert!(plan.evict_paths.is_empty());

        // Deck hidraw + attached companion + external DualSense + DualSense mirror (pad 1) + Remote Play (pad 2)
        // -> keep 1 virtual pad (exact 1:1 with the 1 non-physical controller).
        let plan = plan_virtual_pads(&[hidraw_deck, dualsense], &[pad1, pad2], true, true);
        assert_eq!(plan.open_paths, vec!["/dev/input/event11"]);
        assert!(plan.evict_paths.is_empty());
    }

    #[test]
    fn hotplug_reverse_order_and_unplug_recovery() {
        let dualsense = pad(
            "/dev/input/event15",
            0x05,
            0x054c,
            0x0df2,
            "DualSense Edge Wireless Controller",
        );
        let pad1_early = vpad("/dev/input/event10", 1);
        let pad0_late = vpad("/dev/input/event16", 0);

        // If pad 1 somehow opened first on a lower event node alongside DualSense and pad 0 arrives later,
        // converge to keeping pad 0 and evicting pad 1.
        let plan = plan_virtual_pads(
            &[pad1_early.clone(), dualsense],
            std::slice::from_ref(&pad0_late),
            true,
            false,
        );
        assert_eq!(plan.open_paths, vec!["/dev/input/event16"]);
        assert_eq!(plan.evict_paths, vec!["/dev/input/event10"]);

        // After DualSense is unplugged, if a second virtual pad remains in /dev/input, it opens cleanly again.
        let plan = plan_virtual_pads(&[pad0_late], &[pad1_early], true, false);
        assert_eq!(plan.open_paths, vec!["/dev/input/event10"]);
        assert!(plan.evict_paths.is_empty());
    }

    #[test]
    fn publish_state_wakes_only_on_actual_state_change() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let _lock = crate::pad::TEST_WAKE_LOCK.lock();
        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_cb = Arc::clone(&wakes);
        set_input_wake(Some(Arc::new(move || {
            wakes_cb.fetch_add(1, Ordering::Relaxed);
        })));

        let state = peerparty_base::sync::Mutex::new(State::default());
        let seq0 = input_seq();

        // Identical state must not bump seq or fire the wake callback.
        assert!(!publish_state(&state, State::default()));
        assert_eq!(input_seq(), seq0);
        assert_eq!(wakes.load(Ordering::Relaxed), 0);

        // Actual state transition must bump seq and fire the wake callback once.
        let pressed = State {
            buttons: SOUTH,
            ..State::default()
        };
        assert!(publish_state(&state, pressed));
        assert!(input_seq() > seq0);
        assert_eq!(wakes.load(Ordering::Relaxed), 1);

        // Repeating the same pressed state must not wake again.
        let seq1 = input_seq();
        assert!(!publish_state(&state, pressed));
        assert_eq!(input_seq(), seq1);
        assert_eq!(wakes.load(Ordering::Relaxed), 1);

        set_input_wake(None);
    }

    #[test]
    fn classify_evdev_read_retries_transient_errors_and_stops_on_eof() {
        assert_eq!(classify_evdev_read(Ok(0)), EvdevReadStep::Stop);
        assert_eq!(classify_evdev_read(Ok(24)), EvdevReadStep::Data(24));
        assert_eq!(
            classify_evdev_read(Err(std::io::Error::from(std::io::ErrorKind::Interrupted))),
            EvdevReadStep::Retry
        );
        assert_eq!(
            classify_evdev_read(Err(std::io::Error::from(std::io::ErrorKind::WouldBlock))),
            EvdevReadStep::Retry
        );
        assert_eq!(
            classify_evdev_read(Err(std::io::Error::from(std::io::ErrorKind::NotFound))),
            EvdevReadStep::Stop
        );
    }
}
