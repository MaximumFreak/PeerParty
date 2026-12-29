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
/// Size in bytes of a Linux `struct input_event` on 64-bit targets.
#[cfg(not(unix))]
pub const EVENT_SIZE: usize = 24;

/// Synchronization event type (`EV_SYN`).
pub const EV_SYN: u16 = 0x00;
/// Key/button event type (`EV_KEY`).
pub const EV_KEY: u16 = 0x01;
/// Absolute axis event type (`EV_ABS`).
pub const EV_ABS: u16 = 0x03;
/// Force-feedback event type (`EV_FF`).
#[cfg(any(target_os = "linux", test))]
pub const EV_FF: u16 = 0x15;
/// Force-feedback rumble effect type (`FF_RUMBLE`).
#[cfg(any(target_os = "linux", test))]
pub const FF_RUMBLE: u16 = 0x50;
/// Packet delimiter synchronization code (`SYN_REPORT`).
pub const SYN_REPORT: u16 = 0;
/// Ring-buffer overflow synchronization code (`SYN_DROPPED`).
pub const SYN_DROPPED: u16 = 3;

/// Left stick horizontal axis (`ABS_X`).
pub const ABS_X: u16 = 0x00;
/// Left stick vertical axis (`ABS_Y`).
pub const ABS_Y: u16 = 0x01;
/// The kernel's gamepad layout: Z / Rz the triggers, Rx / Ry the right stick.
pub const ABS_Z: u16 = 0x02;
/// Right stick horizontal axis (`ABS_RX`).
pub const ABS_RX: u16 = 0x03;
/// Right stick vertical axis (`ABS_RY`).
pub const ABS_RY: u16 = 0x04;
/// Right trigger axis (`ABS_RZ`).
pub const ABS_RZ: u16 = 0x05;
/// Digital triggers, on pads without trigger axes.
pub const BTN_TL2: u16 = 0x138;
/// Digital right trigger button (`BTN_TR2`).
pub const BTN_TR2: u16 = 0x139;
/// D-pad hat horizontal axis (`ABS_HAT0X`).
pub const ABS_HAT0X: u16 = 0x10;
/// D-pad hat vertical axis (`ABS_HAT0Y`).
pub const ABS_HAT0Y: u16 = 0x11;

/// Returns cumulative system suspend time in seconds (`CLOCK_BOOTTIME - CLOCK_MONOTONIC`)
/// on Linux, or `0` on non-Linux targets. When this value jumps by `>= 1` between ticks,
/// the host (e.g. Steam Deck) has just woken from real kernel sleep — with zero false
/// positives during reactive UI idle pauses.
#[cfg(any(target_os = "linux", test))]
pub fn suspend_secs() -> u64 {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: `libc::timespec` is a plain C struct where zero-initialization is valid.
        let mut mono: libc::timespec = unsafe { std::mem::zeroed() };
        // SAFETY: `libc::timespec` is a plain C struct where zero-initialization is valid.
        let mut boot: libc::timespec = unsafe { std::mem::zeroed() };
        // SAFETY: `mono` and `boot` are valid mutable `timespec` pointers.
        let ok_mono = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut mono) } == 0;
        // SAFETY: `boot` is a valid mutable `timespec` pointer.
        let ok_boot = unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut boot) } == 0;
        if ok_mono && ok_boot {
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
    /// Event type (`EV_SYN`, `EV_KEY`, `EV_ABS`, etc.).
    pub kind: u16,
    /// Event code within `kind`.
    pub code: u16,
    /// Event payload value.
    pub value: i32,
}

/// The whole events in what one `read` gave (a partial one at the end is dropped: the
/// kernel only hands out whole events).
pub fn events(buf: &[u8]) -> impl Iterator<Item = Event> + '_ {
    let base = EVENT_SIZE - 8;
    buf.as_chunks::<EVENT_SIZE>().0.iter().filter_map(move |e| {
        let tail = e.get(base..base + 8)?;
        let kind = u16::from_ne_bytes(tail.get(0..2)?.try_into().ok()?);
        let code = u16::from_ne_bytes(tail.get(2..4)?.try_into().ok()?);
        let value = i32::from_ne_bytes(tail.get(4..8)?.try_into().ok()?);
        Some(Event { kind, code, value })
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
    const NEEDLE: &[u8] = b"microsoft x-box";
    bus == 0x06
        && product
            .as_bytes()
            .windows(NEEDLE.len())
            .any(|w| w.eq_ignore_ascii_case(NEEDLE))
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
    /// Minimum reported axis value.
    pub min: i32,
    /// Maximum reported axis value.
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
    /// Left stick horizontal axis range (`ABS_X`).
    pub x: AbsRange,
    /// Left stick vertical axis range (`ABS_Y`).
    pub y: AbsRange,
    /// Right stick horizontal axis range (`ABS_RX`).
    pub rx: AbsRange,
    /// Right stick vertical axis range (`ABS_RY`).
    pub ry: AbsRange,
    /// Left trigger axis range (`ABS_Z`).
    pub z: AbsRange,
    /// Right trigger axis range (`ABS_RZ`).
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
    /// Axis ranges queried from the device via `EVIOCGABS`.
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
    /// Creates a translator using kernel positional button mapping.
    #[cfg(test)]
    pub fn new(ranges: Ranges) -> Translate {
        Translate {
            ranges,
            ..Default::default()
        }
    }

    /// Creates a translator with explicit Xbox-label vs. positional face-button mapping.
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
                    self.lt = v;
                } else {
                    self.rt = v;
                }
                None
            }
            (EV_KEY, code) => {
                if let Some(b) = button_for(code, self.xbox_labels) {
                    // 1 down, 2 autorepeat (still down), 0 up.
                    if e.value != 0 {
                        self.buttons |= b;
                    } else {
                        self.buttons &= !b;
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

    /// Returns the accumulated controller state including D-pad hat buttons.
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

#[cfg(unix)]
#[path = "linux_pads_device.rs"]
mod device;

#[cfg(target_os = "linux")]
pub(crate) use device::{FfHandle, clear_non_gamepads, watch_hotplug};
#[cfg(unix)]
pub(crate) use device::{list_kbm_devices, list_kbm_devices_with_wake, scan};

/// Linux UAPI force-feedback trigger descriptor (`struct ff_trigger`).
#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Default)]
#[repr(C)]
pub struct FfTrigger {
    /// Trigger button code.
    pub button: u16,
    /// Minimum delay between triggers in milliseconds.
    pub interval: u16,
}

/// Linux UAPI force-feedback replay timing (`struct ff_replay`).
#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Default)]
#[repr(C)]
pub struct FfReplay {
    /// Effect duration in milliseconds.
    pub length: u16,
    /// Delay before effect playback starts in milliseconds.
    pub delay: u16,
}

/// Linux UAPI force-feedback rumble magnitudes (`struct ff_rumble_effect`).
#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy, Default)]
#[repr(C)]
pub struct FfRumbleEffect {
    /// Strong (low-frequency) motor magnitude.
    pub strong_magnitude: u16,
    /// Weak (high-frequency) motor magnitude.
    pub weak_magnitude: u16,
}

/// Linux UAPI force-feedback effect union (`union ff_effect::u`).
#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy)]
#[repr(C)]
pub union FfUnion {
    /// Rumble effect payload.
    pub rumble: FfRumbleEffect,
    /// Matches `sizeof(struct ff_periodic_effect)` (32 bytes on 64-bit, 28 bytes on 32-bit).
    #[cfg(target_pointer_width = "64")]
    _pad: [usize; 4],
    #[cfg(not(target_pointer_width = "64"))]
    _pad: [u32; 7],
}

/// Linux UAPI force-feedback effect descriptor (`struct ff_effect`) passed to `EVIOCSFF`.
#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Copy)]
#[repr(C)]
pub struct FfEffect {
    /// Effect type constant (e.g. `FF_RUMBLE`).
    pub kind: u16,
    /// Kernel-assigned effect slot ID (`-1` to allocate a new slot).
    pub id: i16,
    /// Direction of the effect.
    pub direction: u16,
    /// Trigger configuration.
    pub trigger: FfTrigger,
    /// Replay timing configuration.
    pub replay: FfReplay,
    /// Type-specific effect payload.
    pub u: FfUnion,
}

#[cfg(any(target_os = "linux", test))]
impl FfEffect {
    /// Constructs a zero-padded `FF_RUMBLE` effect ready for `ioctl(EVIOCSFF)`.
    pub fn rumble(
        id: i16,
        duration_ms: u16,
        strong_magnitude: u16,
        weak_magnitude: u16,
    ) -> FfEffect {
        // Zero-initialize all struct padding and unused union tail bytes before handing
        // the buffer to `ioctl(EVIOCSFF)`.
        // SAFETY: `FfEffect` is a plain C repr(C) struct where all-zero bytes are valid.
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
#[path = "linux_pads_tests.rs"]
mod tests;
