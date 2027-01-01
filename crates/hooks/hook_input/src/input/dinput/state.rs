//! Consolidated process-global state for the DirectInput 8 hook.
//!
//! ## Lock Discipline
//! `DirectInputState` owns three traced mutexes (`devs`, `bound`, `standby_guid`):
//! - Never nest locks across `devs`, `bound`, and `standby_guid`. Each lock is acquired
//!   independently for short in-memory queries/updates and released before calling into
//!   DirectInput COM methods or acquiring another lock.
//! - `standby_dev` and `log_once` atomics are lock-free (`Ordering::Relaxed`).
//! - `dik_layout` uses `Acquire`/`Release` ordering to publish `dik_map` entries.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicUsize, Ordering};

use crate::sys::detour::DetourSlot;
use peerparty_base::sync::traced::Mutex;
use peerparty_protocol::input_shm::InputSnapshot;

use super::abi::{
    Create, CreateDevice, CreateInstance, CreateLegacy, DIPROP_GUIDANDPATH, DevCreateEffect,
    DevGetData, DevGetState, DevRelease, DevSendCommand, DevSetCooperativeLevel, DevSetDataFormat,
    DevSetProperty, EnumDevices, GetClassObject, PropPath,
};
use crate::input::{Slots, device, slot};

pub(super) struct DirectInputDetours {
    pub(super) create: DetourSlot<Create>,
    pub(super) class_object: DetourSlot<GetClassObject>,
    pub(super) class_create: DetourSlot<CreateInstance>,
    pub(super) create_ex: DetourSlot<Create>,
    pub(super) create_a: DetourSlot<CreateLegacy>,
    pub(super) create_w: DetourSlot<CreateLegacy>,
    pub(super) create_device: Slots<CreateDevice, 4>,
    pub(super) enum_devices: Slots<EnumDevices, 4>,
    pub(super) dev_release: Slots<DevRelease, 4>,
    pub(super) dev_property: Slots<DevSetProperty, 4>,
    pub(super) dev_state: Slots<DevGetState, 4>,
    pub(super) dev_data: Slots<DevGetData, 4>,
    pub(super) dev_format: Slots<DevSetDataFormat, 4>,
    pub(super) dev_coop: Slots<DevSetCooperativeLevel, 4>,
    pub(super) dev_effect: Slots<DevCreateEffect, 4>,
    pub(super) dev_command: Slots<DevSendCommand, 4>,
    /// Guards spawning the deferred `hook_existing` worker thread under the loader lock.
    pub(super) deferred_hook_existing: AtomicBool,
}

impl DirectInputDetours {
    const fn new() -> Self {
        Self {
            create: DetourSlot::new(),
            class_object: DetourSlot::new(),
            class_create: DetourSlot::new(),
            create_ex: DetourSlot::new(),
            create_a: DetourSlot::new(),
            create_w: DetourSlot::new(),
            create_device: Slots::new(),
            enum_devices: Slots::new(),
            dev_release: Slots::new(),
            dev_property: Slots::new(),
            dev_state: Slots::new(),
            dev_data: Slots::new(),
            dev_format: Slots::new(),
            dev_coop: Slots::new(),
            dev_effect: Slots::new(),
            dev_command: Slots::new(),
            deferred_hook_existing: AtomicBool::new(false),
        }
    }
}

pub(super) static DETOURS: DirectInputDetours = DirectInputDetours::new();

/// Reads held back while the overlay showed, split-screen joystick reads, and event sequence counter.
pub(in crate::input) struct DirectInputCounters {
    pub(in crate::input) held: AtomicU32,
    pub(in crate::input) reads: AtomicU32,
    sequence: AtomicU32,
}

impl DirectInputCounters {
    const fn new() -> Self {
        Self {
            held: AtomicU32::new(0),
            reads: AtomicU32::new(0),
            sequence: AtomicU32::new(1),
        }
    }

    pub(super) fn next_sequence(&self) -> u32 {
        self.sequence.fetch_add(1, Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(super) fn reset(&self) {
        self.held.store(0, Ordering::Relaxed);
        self.reads.store(0, Ordering::Relaxed);
        self.sequence.store(1, Ordering::Relaxed);
    }
}

pub(in crate::input) static COUNTERS: DirectInputCounters = DirectInputCounters::new();

/// What kind of device one is (`GetCapabilities`' device type).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Keyboard,
    Mouse,
    Joystick,
    Other,
}

/// What a device's data format puts where.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum What {
    /// X, Y, Z, Rx, Ry, Rz, then two sliders.
    Axis(u8),
    Pov(u8),
    Button(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Obj {
    pub(super) ofs: u32,
    pub(super) what: What,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Format {
    pub(super) size: u32,
    pub(super) objs: Vec<Obj>,
}

/// Last synced state for a pinned DirectInput mouse. `deltas` is `None` when the
/// baseline was invalidated (e.g. during `Policy::BlockAll` where live mouse counters
/// are unavailable) so the next active read latches the current counters with zero jump.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct MouseLast {
    pub(super) deltas: Option<(i32, i32, i32)>,
    pub(super) buttons: u32,
}

pub(super) type ObjectRanges = Arc<[Option<(i32, i32)>]>;

/// One device, as asked once (and its format as the game set it). Copied out of `STATE.devs`
/// on every read, so what's big is shared.
#[derive(Clone)]
pub(super) struct Dev {
    pub(super) this: usize,
    pub(super) kind: Kind,
    pub(super) dev_type: u32,
    pub(super) hid: Option<device::Hid>,
    /// An XInput controller's HID side (`&IG_` in its path): XInput's routing decides.
    pub(super) xinput_side: bool,
    pub(super) format: Option<Arc<Format>>,
    /// Each format object's range (`DIPROP_RANGE`), asked at the first read.
    pub(super) ranges: Option<ObjectRanges>,
    /// The last state its buffered reads handed out (a joystick carrying the virtual pad,
    /// or a pinned DirectInput keyboard).
    pub(super) last: Option<Arc<[u8]>>,
    /// Last synced delta counters and buttons read for a pinned DirectInput mouse.
    pub(super) last_mouse: Option<MouseLast>,
}

/// Per-seat bindings from DirectInput joystick object pointer `this` to in-game pad port
/// `0..MAX_PADS_PER_INSTANCE`, plus whether the binding was learnt by live button match.
pub(super) struct BoundState {
    pub(super) stamp: u64,
    pub(super) entries: Vec<(usize, usize, bool)>,
}

impl BoundState {
    const fn new() -> Self {
        Self {
            stamp: 0,
            entries: Vec::new(),
        }
    }
}

/// One-shot diagnostic log guards for DirectInput hooks.
pub(super) struct DirectInputLogOnce {
    pub(super) state_kb: AtomicBool,
    pub(super) state_mouse: AtomicBool,
    pub(super) data_kb_active: AtomicBool,
    pub(super) data_mouse_active: AtomicBool,
    pub(super) data_kb_unfocused: AtomicBool,
    pub(super) standby_anchor: AtomicBool,
    pub(super) xinput_side_pad: AtomicBool,
    pub(super) enum_dropped: AtomicU32,
}

impl DirectInputLogOnce {
    const fn new() -> Self {
        Self {
            state_kb: AtomicBool::new(false),
            state_mouse: AtomicBool::new(false),
            data_kb_active: AtomicBool::new(false),
            data_mouse_active: AtomicBool::new(false),
            data_kb_unfocused: AtomicBool::new(false),
            standby_anchor: AtomicBool::new(false),
            xinput_side_pad: AtomicBool::new(false),
            enum_dropped: AtomicU32::new(u32::MAX),
        }
    }

    #[cfg(test)]
    fn reset(&self) {
        self.state_kb.store(false, Ordering::Relaxed);
        self.state_mouse.store(false, Ordering::Relaxed);
        self.data_kb_active.store(false, Ordering::Relaxed);
        self.data_mouse_active.store(false, Ordering::Relaxed);
        self.data_kb_unfocused.store(false, Ordering::Relaxed);
        self.standby_anchor.store(false, Ordering::Relaxed);
        self.xinput_side_pad.store(false, Ordering::Relaxed);
        self.enum_dropped.store(u32::MAX, Ordering::Relaxed);
    }
}

/// Consolidated runtime state for DirectInput device tracking, seat bindings, standby anchor,
/// keyboard layout scan-code cache, and one-shot log guards.
pub(super) struct DirectInputState {
    pub(super) devs: Mutex<Vec<Dev>>,
    pub(super) bound: Mutex<BoundState>,
    /// Cloaked standby DirectInput `&IG_` joystick anchor opened while unseated with
    /// `INPUT_FLAG_PAD_STANDBY`: stays at rest while unseated and carries `Joy::Pad(port 0)`
    /// once a controller claims the seat (unless the game opens the real HID pad natively).
    pub(super) standby_dev: AtomicUsize,
    pub(super) standby_guid: Mutex<Option<[u8; 16]>>,
    /// Cached VK -> `DIK_*` scan codes for `dik_layout` (0: uninitialized).
    pub(super) dik_map: [AtomicU8; 256],
    pub(super) dik_layout: AtomicUsize,
    pub(super) log_once: DirectInputLogOnce,
}

impl DirectInputState {
    const fn new() -> Self {
        Self {
            devs: Mutex::new("input.dinput.devs", Vec::new()),
            bound: Mutex::new("input.dinput.bound", BoundState::new()),
            standby_dev: AtomicUsize::new(0),
            standby_guid: Mutex::new("input.dinput.standby_guid", None),
            dik_map: [const { AtomicU8::new(0) }; 256],
            dik_layout: AtomicUsize::new(0),
            log_once: DirectInputLogOnce::new(),
        }
    }

    /// Resets all mutable runtime state and counters for isolated unit tests.
    #[cfg(test)]
    pub(super) fn reset(&self) {
        super::super::lock_state(&self.devs, "dinput::devs").clear();
        {
            let mut bound = super::super::lock_state(&self.bound, "dinput::bound");
            bound.stamp = 0;
            bound.entries.clear();
        }
        self.standby_dev.store(0, Ordering::Relaxed);
        *super::super::lock_state(&self.standby_guid, "dinput::standby_guid") = None;
        self.log_once.reset();
        COUNTERS.reset();
    }
}

pub(super) static STATE: DirectInputState = DirectInputState::new();

/// Queries DirectInput device `this` for its kind (`GetCapabilities`, slot 3) and, for
/// a HID device, its path (`DIPROP_GUIDANDPATH`, slot 5) without caching it in `STATE.devs`.
/// Used by temporary enumeration probes (`hidden_from_copy`) that immediately release
/// the COM object before `IDirectInputDevice::Release` may even be hooked.
pub(super) fn probe_dev(this: usize) -> Dev {
    type GetCaps = unsafe extern "system" fn(usize, *mut [u32; 11]) -> i32;
    // SAFETY: `this` is a live `IDirectInputDevice8` COM pointer whose vtable slot 3 is `GetCapabilities`.
    let caps: GetCaps = unsafe { std::mem::transmute(slot(this, 3)) };
    let mut c = [0u32; 11];
    c[0] = 44;
    // DIDEVCAPS.dwDevType's low byte (DI8DEVTYPE_* and legacy DIDEVTYPE_*).
    // SAFETY: `this` is a live `IDirectInputDevice8` pointer and `&mut c` is a 44-byte initialized `DIDEVCAPS`.
    let (dev_type, mut kind) = if unsafe { caps(this, &mut c) } < 0 {
        (0, Kind::Other)
    } else {
        let kind = match c[2] & 0xFF {
            0x13 | 0x03 => Kind::Keyboard,
            0x12 | 0x02 | 0x1A => Kind::Mouse,
            0x14..=0x19 | 0x1B..=0x1C | 0x04 => Kind::Joystick,
            _ => Kind::Other,
        };
        (c[2], kind)
    };
    type GetProperty = unsafe extern "system" fn(usize, usize, *mut PropPath) -> i32;
    // SAFETY: `this` is a live `IDirectInputDevice8` COM pointer whose vtable slot 5 is `GetProperty`.
    let get: GetProperty = unsafe { std::mem::transmute(slot(this, 5)) };
    let mut p = PropPath {
        size: size_of::<PropPath>() as u32,
        header_size: 16,
        obj: 0,
        how: 0,
        class: [0; 16],
        path: [0; 260],
    };
    let (hid, xinput_side) = if kind != Kind::Keyboard
        && kind != Kind::Mouse
        // SAFETY: `this` is a live `IDirectInputDevice8` pointer and `&mut p` is a valid initialized `DIPROPGUIDANDPATH`.
        && unsafe { get(this, DIPROP_GUIDANDPATH, &mut p) } >= 0
    {
        let n = p
            .path
            .iter()
            .position(|c| *c == 0)
            .unwrap_or(p.path.len().saturating_sub(1));
        let path = p.path.get(..=n).unwrap_or(&p.path);
        (device::of_path(path), device::is_xinput_path(path))
    } else {
        (None, false)
    };
    // Generic `DI8DEVTYPE_DEVICE` (0x11) / `DIDEVTYPE_DEVICE` (0x01) is only treated as a
    // joystick when its HID collection is actually a game controller.
    if kind == Kind::Other
        && matches!(dev_type & 0xFF, 0x11 | 0x01)
        && hid.is_some_and(|h| h.controller)
    {
        kind = Kind::Joystick;
    }
    Dev {
        this,
        kind,
        dev_type,
        hid,
        xinput_side,
        format: None,
        ranges: None,
        last: None,
        last_mouse: None,
    }
}

/// Copyable subset of [`Dev`] without `Arc` fields so `Keyboard`/`Mouse` hot-path polls
/// avoid refcount traffic on `format`, `ranges`, and `last`.
#[derive(Clone, Copy)]
pub(super) struct DevSummary {
    pub(super) kind: Kind,
    pub(super) last_mouse: Option<MouseLast>,
}

impl Dev {
    pub(super) fn summary(&self) -> DevSummary {
        DevSummary {
            kind: self.kind,
            last_mouse: self.last_mouse,
        }
    }
}

/// Device `this`, queried once via `probe_dev` and cached in `STATE.devs` until `remove_dev`.
pub(super) fn dev(this: usize) -> Dev {
    if let Some(d) = super::super::lock_state(&STATE.devs, "dinput::devs")
        .iter()
        .find(|d| d.this == this)
    {
        return d.clone();
    }
    let d = probe_dev(this);
    let mut devs = super::super::lock_state(&STATE.devs, "dinput::devs");
    if let Some(known) = devs.iter().find(|k| k.this == this) {
        return known.clone();
    }
    if devs.len() >= 32 {
        devs.remove(0);
    }
    devs.push(d.clone());
    d
}

/// Calls `f` with a borrowed reference to cached device `this` (probing on first miss),
/// avoiding `Dev::clone` `Arc` refcount bumps on high-frequency polls.
pub(super) fn with_dev<R>(this: usize, f: impl FnOnce(&Dev) -> R) -> R {
    {
        let devs = super::super::lock_state(&STATE.devs, "dinput::devs");
        if let Some(d) = devs.iter().find(|d| d.this == this) {
            return f(d);
        }
    }
    let d = probe_dev(this);
    let mut devs = super::super::lock_state(&STATE.devs, "dinput::devs");
    if let Some(known) = devs.iter().find(|k| k.this == this) {
        return f(known);
    }
    if devs.len() >= 32 {
        devs.remove(0);
    }
    devs.push(d);
    match devs.last() {
        Some(inserted) => f(inserted),
        None => f(&probe_dev(this)),
    }
}

/// Returns the `Copy` [`DevSummary`] for device `this` without cloning any `Arc` fields.
pub(super) fn dev_summary(this: usize) -> DevSummary {
    with_dev(this, Dev::summary)
}

pub(super) fn update_dev(this: usize, f: impl FnOnce(&mut Dev)) {
    if let Some(d) = super::super::lock_state(&STATE.devs, "dinput::devs")
        .iter_mut()
        .find(|d| d.this == this)
    {
        f(d);
    }
}

pub(super) fn unbind_dev(this: usize) {
    super::super::lock_state(&STATE.bound, "dinput::bound")
        .entries
        .retain(|(d, _, _)| *d != this);
}

pub(super) fn remove_dev(this: usize) {
    let _ = STATE
        .standby_dev
        .compare_exchange(this, 0, Ordering::Relaxed, Ordering::Relaxed);
    super::super::lock_state(&STATE.devs, "dinput::devs").retain(|d| d.this != this);
    unbind_dev(this);
}

pub(super) fn allow_standby_guid(guid: &[u8; 16]) -> bool {
    let mut guard = super::super::lock_state(&STATE.standby_guid, "dinput::standby_guid");
    match *guard {
        Some(g) => g == *guid,
        None => {
            *guard = Some(*guid);
            true
        }
    }
}

pub(super) fn has_other_own_joystick(this: usize, snap: &InputSnapshot) -> bool {
    super::super::lock_state(&STATE.devs, "dinput::devs")
        .iter()
        .any(|o| {
            o.this != this
                && o.kind == Kind::Joystick
                && o.hid.is_some_and(|h| device::is_own(&h, snap))
        })
}

pub(super) fn has_other_own_joystick_for_key(this: usize, key: u64) -> bool {
    key != 0
        && super::super::lock_state(&STATE.devs, "dinput::devs")
            .iter()
            .any(|o| o.this != this && o.kind == Kind::Joystick && o.hid.is_some_and(|h| h.is(key)))
}

/// The overlay closed: ranges are asked again at the next read.
pub(in crate::input) fn hidden() {
    for d in super::super::lock_state(&STATE.devs, "dinput::devs").iter_mut() {
        d.ranges = None;
    }
}

/// Controllers changed: which device is which is asked again, and the virtual pad's
/// joystick chosen again.
pub(in crate::input) fn devices_changed() {
    super::super::lock_state(&STATE.devs, "dinput::devs")
        .iter_mut()
        .for_each(|d| d.ranges = None);
    super::super::lock_state(&STATE.bound, "dinput::bound")
        .entries
        .clear();
    if STATE.standby_dev.load(Ordering::Relaxed) == 0 {
        *super::super::lock_state(&STATE.standby_guid, "dinput::standby_guid") = None;
    }
}
