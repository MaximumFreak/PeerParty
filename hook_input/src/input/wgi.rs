//! Windows.Gaming.Input: the controller classes' `GetCurrentReading` (Gamepad,
//! RawGameController, UINavigationController, ArcadeStick, FlightStick, RacingWheel) and
//! `Gamepad.Vibration`, driven by `input::policy()`. Their interfaces' method order and
//! the readings' layouts are Windows' own metadata's (Windows.Gaming.winmd).
//!
//! - `Policy::PassThrough`: passes through and learns raw controller axis rest positions.
//! - `Policy::BlockAll`: every reading at rest (timestamp kept): no buttons, hats
//!   centred, axes at their learnt rest.
//! - `Policy::Virtual(snap)`: Windows lists every controller on the PC, but a copy has
//!   one. One gamepad carries the copy's controller (`VirtualPad` into its reading) and
//!   the others read at rest; the copy's own physical pad is learnt as the one whose
//!   buttons go down with the copy's controller's, and until then the first one read
//!   stands in. The same goes for UINavigationController (menus) and RawGameController
//!   (its own reads as it is). Arcade sticks, flight sticks and wheels are no copy's
//!   (split screen seats gamepads) and read at rest. Vibration reaches the copy's own
//!   controller alone: its gamepad once learnt, else its XInput slot.

use peerparty_base::sync::{Mutex, traced};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use peerparty_protocol::input_shm::VirtualPad;
use retour::GenericDetour;

use super::{Policy, arm_once as arm, module, policy, proc_addr, release, slot};
use crate::log;

type GamepadReading = unsafe extern "system" fn(usize, *mut u8) -> i32;
type RawReading =
    unsafe extern "system" fn(usize, u32, *mut u8, u32, *mut i32, u32, *mut f64, *mut u64) -> i32;
type PutVibration = unsafe extern "system" fn(usize, Vibration) -> i32;
type RoGetFactory = unsafe extern "system" fn(usize, *const [u8; 16], *mut usize) -> i32;
type GetVectorView = unsafe extern "system" fn(usize, *mut usize) -> i32;
type AddEventHandler = unsafe extern "system" fn(usize, usize, *mut i64) -> i32;

/// `Windows.Gaming.Input.GamepadVibration`: left and right motors, the triggers'.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Vibration {
    left: f64,
    right: f64,
    left_trigger: f64,
    right_trigger: f64,
}

struct WgiDetours {
    gamepad: OnceLock<GenericDetour<GamepadReading>>,
    raw: OnceLock<GenericDetour<RawReading>>,
    vibration: OnceLock<GenericDetour<PutVibration>>,
    nav: OnceLock<GenericDetour<GamepadReading>>,
    arcade: OnceLock<GenericDetour<GamepadReading>>,
    flight: OnceLock<GenericDetour<GamepadReading>>,
    wheel: OnceLock<GenericDetour<GamepadReading>>,
    ro_factory: OnceLock<GenericDetour<RoGetFactory>>,
    get_gamepads: OnceLock<GenericDetour<GetVectorView>>,
    get_raws: OnceLock<GenericDetour<GetVectorView>>,
    get_navs: OnceLock<GenericDetour<GetVectorView>>,
    add_gamepad_added: OnceLock<GenericDetour<AddEventHandler>>,
    add_raw_added: OnceLock<GenericDetour<AddEventHandler>>,
    add_nav_added: OnceLock<GenericDetour<AddEventHandler>>,
}

impl WgiDetours {
    const fn new() -> Self {
        Self {
            gamepad: OnceLock::new(),
            raw: OnceLock::new(),
            vibration: OnceLock::new(),
            nav: OnceLock::new(),
            arcade: OnceLock::new(),
            flight: OnceLock::new(),
            wheel: OnceLock::new(),
            ro_factory: OnceLock::new(),
            get_gamepads: OnceLock::new(),
            get_raws: OnceLock::new(),
            get_navs: OnceLock::new(),
            add_gamepad_added: OnceLock::new(),
            add_raw_added: OnceLock::new(),
            add_nav_added: OnceLock::new(),
        }
    }
}

static DETOURS: WgiDetours = WgiDetours::new();

struct WgiCounters {
    /// Which of the hooks are in (a slot taken whose hook couldn't be switched on isn't).
    enabled: AtomicU32,
    tried: AtomicU32,
    reads: AtomicU32,
    busy: AtomicBool,
}

impl WgiCounters {
    const fn new() -> Self {
        Self {
            enabled: AtomicU32::new(0),
            tried: AtomicU32::new(0),
            reads: AtomicU32::new(0),
            busy: AtomicBool::new(false),
        }
    }
}

static COUNTERS: WgiCounters = WgiCounters::new();
const GAMEPAD_BIT: u32 = 1;
const RAW_BIT: u32 = 2;

pub(super) fn take_reads() -> u32 {
    COUNTERS.reads.swap(0, Ordering::Relaxed)
}
/// Raw controllers' axes when held, per controller (`MAX_HELD_RAW` of them at most).
static AXES: traced::Mutex<Vec<(usize, Vec<f64>)>> =
    traced::Mutex::new("input.wgi.axes", Vec::new());
const MAX_HELD_RAW: usize = 16;
/// Where each raw controller's axes sit while passing through.
static REST: traced::Mutex<Vec<(usize, Vec<Rest>)>> =
    traced::Mutex::new("input.wgi.rest", Vec::new());

/// How often an axis was seen in each twentieth of its range (0..=1).
#[derive(Clone, Copy, Default)]
struct Rest {
    bins: [u16; 21],
}

impl Rest {
    fn bin(v: f64) -> usize {
        (v.clamp(0.0, 1.0) * 20.0).round() as usize
    }

    fn saw(&mut self, v: f64) {
        let b = &mut self.bins[Self::bin(v)];
        if *b == u16::MAX {
            for x in &mut self.bins {
                *x /= 2;
            }
        }
        self.bins[Self::bin(v)] += 1;
    }

    fn rest(&self) -> Option<f64> {
        let total: u32 = self.bins.iter().map(|&b| u32::from(b)).sum();
        if total < 120 {
            return None;
        }
        let (i, _) = self.bins.iter().enumerate().max_by_key(|(_, b)| **b)?;
        Some(i as f64 / 20.0)
    }
}

fn held_axis(rest: Option<f64>, at_open: f64) -> f64 {
    match rest {
        Some(r) => r,
        None if (at_open - 0.5).abs() < 0.15 => 0.5,
        None => at_open,
    }
}

const IID_GAMEPAD_STATICS: [u8; 16] = super::guid(
    0x8BBCE529,
    0xD49C,
    0x39E9,
    [0x95, 0x60, 0xE4, 0x7D, 0xDE, 0x96, 0xB7, 0xC8],
);
const IID_RAW_STATICS: [u8; 16] = super::guid(
    0xEB8D0792,
    0xE95A,
    0x4B19,
    [0xAF, 0xC7, 0x0A, 0x59, 0xF8, 0xBF, 0x75, 0x9E],
);
const IID_NAV_STATICS: [u8; 16] = super::guid(
    0x2F14930A,
    0xF6F8,
    0x4A48,
    [0x8D, 0x89, 0x94, 0x78, 0x6C, 0xCA, 0x0C, 0x2E],
);
const IID_ARCADE_STATICS: [u8; 16] = super::guid(
    0x5C37B8C8,
    0x37B1,
    0x4AD8,
    [0x94, 0x58, 0x20, 0x0F, 0x1A, 0x30, 0x01, 0x8E],
);
const IID_FLIGHT_STATICS: [u8; 16] = super::guid(
    0x5514924A,
    0xFECC,
    0x435E,
    [0x83, 0xDC, 0x5C, 0xEC, 0x8A, 0x18, 0xA5, 0x20],
);
const IID_WHEEL_STATICS: [u8; 16] = super::guid(
    0x3AC12CD5,
    0x581B,
    0x4936,
    [0x9F, 0x94, 0x69, 0xF1, 0xE6, 0x51, 0x4C, 0x7D],
);
const IID_IRAW_GAME_CONTROLLER2: [u8; 16] = super::guid(
    0x43C0C035,
    0xBB73,
    0x4756,
    [0xA7, 0x87, 0x3E, 0xD6, 0xBE, 0xA6, 0x17, 0xBD],
);
const IID_IUNKNOWN: [u8; 16] = super::guid(
    0x00000000,
    0x0000,
    0x0000,
    [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
);
const IID_IINSPECTABLE: [u8; 16] = super::guid(
    0xAF86E2E0,
    0xB12D,
    0x4C6A,
    [0x9C, 0x5A, 0xD7, 0xAA, 0x65, 0x10, 0x1E, 0x90],
);
const IID_IWEAK_REFERENCE_SOURCE: [u8; 16] = super::guid(
    0x00000038,
    0x0000,
    0x0000,
    [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
);
const IID_IAGILEOBJECT: [u8; 16] = super::guid(
    0x94EA2B94,
    0xE9CC,
    0x49E0,
    [0xC0, 0xFF, 0xEE, 0x64, 0xCA, 0x8F, 0x5B, 0x90],
);
const IID_EVENT_HANDLER_GAMEPAD: [u8; 16] = super::guid(
    0x8A7639EE,
    0x624A,
    0x501A,
    [0xBB, 0x53, 0x56, 0x2D, 0x1E, 0xC1, 0x1B, 0x52],
);
const IID_EVENT_HANDLER_RAW: [u8; 16] = super::guid(
    0x00621C22,
    0x42E8,
    0x529F,
    [0x92, 0x70, 0x83, 0x6B, 0x32, 0x93, 0x1D, 0x72],
);
const IID_EVENT_HANDLER_NAV: [u8; 16] = super::guid(
    0x9EAEC424,
    0x75C1,
    0x5871,
    [0x8D, 0xA9, 0xCE, 0x59, 0x0C, 0x65, 0x30, 0x45],
);

/// Tiny COM proxy wrapping a WinRT `ITypedEventHandler<IInspectable*, T*>` passed to
/// `add_*Added`: hooks the controller class's vtable synchronously when WinRT fires
/// `Invoke(sender, item)`, BEFORE the game's own handler ever receives `item`.
#[repr(C)]
struct EventProxyVtbl {
    query_interface: unsafe extern "system" fn(*mut EventProxy, *const [u8; 16], *mut usize) -> i32,
    add_ref: unsafe extern "system" fn(*mut EventProxy) -> u32,
    release: unsafe extern "system" fn(*mut EventProxy) -> u32,
    invoke: unsafe extern "system" fn(*mut EventProxy, usize, usize) -> i32,
}

#[repr(C)]
struct EventProxy {
    vtbl: *const EventProxyVtbl,
    refs: AtomicU32,
    inner: usize,
    expected_iid: [u8; 16],
    on_item: fn(usize) -> usize,
}

static EVENT_PROXY_VTBL: EventProxyVtbl = EventProxyVtbl {
    query_interface: proxy_qi,
    add_ref: proxy_add_ref,
    release: proxy_release,
    invoke: proxy_invoke,
};

unsafe fn add_ref_raw(obj: usize) {
    if obj != 0 {
        let f: unsafe extern "system" fn(usize) -> u32 =
            unsafe { std::mem::transmute(slot(obj, 1)) };
        unsafe { f(obj) };
    }
}

unsafe fn query_interface_raw(obj: usize, iid: &[u8; 16]) -> usize {
    if obj == 0 {
        return 0;
    }
    let qi: unsafe extern "system" fn(usize, *const [u8; 16], *mut usize) -> i32 =
        unsafe { std::mem::transmute(slot(obj, 0)) };
    let mut out = 0usize;
    if unsafe { qi(obj, iid, &mut out) } >= 0 {
        out
    } else {
        0
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn proxy_qi(this: *mut EventProxy, iid: *const [u8; 16], out: *mut usize) -> i32 {
        if out.is_null() {
            return -2147467261i32; // E_POINTER
        }
        unsafe { *out = 0 };
        if this.is_null() || iid.is_null() {
            return -2147467262i32; // E_NOINTERFACE
        }
        let want = unsafe { *iid };
        let p = unsafe { &*this };
        // Only answer IIDs backed by our 4-slot vtable, and only claim `IAgileObject` when
        // the wrapped delegate is itself agile (so STA delegates keep apartment marshaling).
        let accept = want == IID_IUNKNOWN
            || want == p.expected_iid
            || (want == IID_IAGILEOBJECT && {
                let probe = unsafe { query_interface_raw(p.inner, &IID_IAGILEOBJECT) };
                if probe != 0 {
                    release(probe);
                    true
                } else {
                    false
                }
            });
        if accept {
            unsafe { proxy_add_ref(this) };
            unsafe { *out = this as usize };
            0
        } else {
            -2147467262i32 // E_NOINTERFACE
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn proxy_add_ref(this: *mut EventProxy) -> u32 {
        if this.is_null() {
            return 0;
        }
        unsafe { (*this).refs.fetch_add(1, Ordering::Relaxed) + 1 }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn proxy_release(this: *mut EventProxy) -> u32 {
        if this.is_null() {
            return 0;
        }
        let prev = unsafe { (*this).refs.fetch_sub(1, Ordering::AcqRel) };
        if prev == 1 {
            let boxed = unsafe { Box::from_raw(this) };
            release(boxed.inner);
            0
        } else {
            prev - 1
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn proxy_invoke(this: *mut EventProxy, sender: usize, item: usize) -> i32 {
        if this.is_null() {
            return -2147467259i32; // E_FAIL
        }
        let p = unsafe { &*this };
        if item != 0 {
            (p.on_item)(item);
        }
        if p.inner == 0 {
            return 0;
        }
        let f: unsafe extern "system" fn(usize, usize, usize) -> i32 = unsafe { std::mem::transmute(slot(p.inner, 3)) };
        unsafe { f(p.inner, sender, item) }
    }
}

fn wrap_event_handler(inner: usize, expected_iid: [u8; 16], on_item: fn(usize) -> usize) -> usize {
    if inner == 0 {
        return 0;
    }
    unsafe { add_ref_raw(inner) };
    Box::into_raw(Box::new(EventProxy {
        vtbl: &EVENT_PROXY_VTBL,
        refs: AtomicU32::new(1),
        inner,
        expected_iid,
        on_item,
    })) as usize
}

/// Cached identity metadata for an `IRawGameController` COM object pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RawMeta {
    vid: u16,
    pid: u16,
    /// Stable WGI device ID (`wgi_stable_id` of `NonRoamableId`).
    wgi_id: u64,
    /// `hid_instance_key` extracted from `NonRoamableId` when it carries a HID path (`0` if unavailable).
    hid_inst: u64,
}

struct RawMetaEntry {
    raw: usize,
    /// Owned `IWeakReference*` for `raw`: does not keep the controller alive, and
    /// resolves to null once the original COM instance is destroyed so pointer reuse
    /// (ABA) across disconnect/reconnect cannot return stale metadata.
    weak_ref: usize,
    meta: Option<RawMeta>,
}

struct RawMetaCache {
    entries: Mutex<Vec<RawMetaEntry>>,
}

impl RawMetaCache {
    const fn new() -> Self {
        Self {
            entries: Mutex::new(Vec::new()),
        }
    }

    fn get_or_query(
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
            let entries = self.entries.lock();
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
                let mut entries = self.entries.lock();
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
                let mut entries = self.entries.lock();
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

    fn clear(&self, release_weak: impl Fn(usize)) {
        let drained: Vec<usize> = {
            let mut entries = self.entries.lock();
            entries.drain(..).map(|e| e.weak_ref).collect()
        };
        for wr in drained {
            release_weak(wr);
        }
    }
}

static RAW_META: RawMetaCache = RawMetaCache::new();

/// Queries `IWeakReferenceSource::GetWeakReference` on a WinRT COM object (`0` if unsupported).
unsafe fn get_weak_ref(obj: usize) -> usize {
    let src = unsafe { query_interface_raw(obj, &IID_IWEAK_REFERENCE_SOURCE) };
    if src == 0 {
        return 0;
    }
    let get_weak: unsafe extern "system" fn(usize, *mut usize) -> i32 =
        unsafe { std::mem::transmute(slot(src, 3)) };
    let mut weak = 0usize;
    let ok = unsafe { get_weak(src, &mut weak) } >= 0;
    release(src);
    if ok { weak } else { 0 }
}

/// Returns `true` iff the WinRT object referenced by `IWeakReference` `weak` is still alive.
unsafe fn weak_ref_alive(weak: usize) -> bool {
    if weak == 0 {
        return false;
    }
    let resolve: unsafe extern "system" fn(usize, *const [u8; 16], *mut usize) -> i32 =
        unsafe { std::mem::transmute(slot(weak, 3)) };
    let mut resolved = 0usize;
    let hr = unsafe { resolve(weak, &IID_IINSPECTABLE, &mut resolved) };
    if hr >= 0 && resolved != 0 {
        release(resolved);
        true
    } else {
        false
    }
}

/// Extracts a `hid_instance_key` from a WinRT `IRawGameController2::NonRoamableId` string
/// (e.g. `HID\VID_045E&PID_028E&IG_00\7&1234&0&0000` or `\\?\HID#VID_...#...#{guid}`).
pub(super) fn hid_key_from_non_roamable(vid: u16, pid: u16, non_roamable: &str) -> u64 {
    let trimmed = non_roamable.trim();
    if trimmed.is_empty() {
        return 0;
    }
    if let Some(k) = peerparty_protocol::input_shm::hid_instance_key(vid, pid, trimmed) {
        return k;
    }
    // WinRT `NonRoamableId` commonly uses backslashes (`HID\VID_...&IG_00\7&...&0000`)
    // instead of device-interface `#` delimiters.
    let normalized = trimmed.replace('\\', "#");
    if let Some(k) = peerparty_protocol::input_shm::hid_instance_key(vid, pid, &normalized) {
        return k;
    }
    // Some drivers prefix with `{guid}\HID\...` or `USB\...`; locate an embedded `HID\` segment.
    let lower = trimmed.to_ascii_lowercase();
    if let Some(at) = lower.find("hid\\").or_else(|| lower.find("hid#")) {
        let tail = trimmed[at..].replace('\\', "#");
        if let Some(k) = peerparty_protocol::input_shm::hid_instance_key(vid, pid, &tail) {
            return k;
        }
    }
    0
}

/// Reads and caches `(vid, pid, wgi_id, hid_inst)` for `IRawGameController` object `raw`,
/// validating liveness via `IWeakReference` on cache hit to guard against COM pointer reuse.
fn raw_meta_of(raw: usize) -> Option<RawMeta> {
    RAW_META.get_or_query(
        raw,
        |wr| unsafe { add_ref_raw(wr) },
        |wr| unsafe { weak_ref_alive(wr) },
        release,
        |obj| unsafe { get_weak_ref(obj) },
        |obj| unsafe { query_raw_meta(obj) },
    )
}

unsafe fn query_raw_meta(raw: usize) -> Option<RawMeta> {
    let get_pid: unsafe extern "system" fn(usize, *mut u16) -> i32 =
        unsafe { std::mem::transmute(slot(raw, 9)) };
    let get_vid: unsafe extern "system" fn(usize, *mut u16) -> i32 =
        unsafe { std::mem::transmute(slot(raw, 10)) };
    let (mut vid, mut pid) = (0u16, 0u16);
    if unsafe { get_vid(raw, &mut vid) } < 0 || unsafe { get_pid(raw, &mut pid) } < 0 {
        return None;
    }
    let mut nrid = String::new();
    let raw2 = unsafe { query_interface_raw(raw, &IID_IRAW_GAME_CONTROLLER2) };
    if raw2 != 0 {
        let get_id: unsafe extern "system" fn(usize, *mut usize) -> i32 =
            unsafe { std::mem::transmute(slot(raw2, 7)) };
        let mut hs = 0usize;
        if unsafe { get_id(raw2, &mut hs) } >= 0
            && hs != 0
            && let Some(combase) = module("combase.dll")
        {
            type GetBuf = unsafe extern "system" fn(usize, *mut u32) -> *const u16;
            type DelStr = unsafe extern "system" fn(usize) -> i32;
            if let (Some(buf_a), Some(del_a)) = (
                proc_addr(combase, c"WindowsGetStringRawBuffer".as_ptr().cast()),
                proc_addr(combase, c"WindowsDeleteString".as_ptr().cast()),
            ) {
                let get_buf: GetBuf = unsafe { std::mem::transmute(buf_a) };
                let del_str: DelStr = unsafe { std::mem::transmute(del_a) };
                let mut len = 0u32;
                let ptr = unsafe { get_buf(hs, &mut len) };
                if !ptr.is_null() && len > 0 {
                    nrid = String::from_utf16_lossy(unsafe {
                        std::slice::from_raw_parts(ptr, len as usize)
                    });
                }
                unsafe { del_str(hs) };
            }
        }
        release(raw2);
    }
    let wgi_id = if nrid.trim().is_empty() {
        0
    } else {
        peerparty_protocol::input_shm::wgi_stable_id(&nrid, vid, pid, 0)
    };
    let hid_inst = hid_key_from_non_roamable(vid, pid, &nrid);
    Some(RawMeta {
        vid,
        pid,
        wgi_id,
        hid_inst,
    })
}

/// Whether the gamepad and raw controller reads are both hooked (the others come along
/// when there's such a controller).
fn both() -> bool {
    COUNTERS.enabled.load(Ordering::Relaxed) & (GAMEPAD_BIT | RAW_BIT) == GAMEPAD_BIT | RAW_BIT
}

/// Hooks `combase.dll`'s `RoGetActivationFactory` export so `Windows.Gaming.Input`
/// statics are intercepted synchronously when the game first requests them (no polling
/// race). Safe under the loader lock: detours an already-loaded export and calls nothing.
pub(super) fn hook_factory() {
    if DETOURS.ro_factory.get().is_some() {
        return;
    }
    let Some(combase) = module("combase.dll") else {
        return;
    };
    if let Some(a) = proc_addr(combase, c"RoGetActivationFactory".as_ptr().cast()) {
        arm(
            &DETOURS.ro_factory,
            a,
            ro_get_activation_factory as RoGetFactory,
            "RoGetActivationFactory",
        );
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn ro_get_activation_factory(class_id: usize, iid: *const [u8; 16], out: *mut usize) -> i32 {
        let Some(h) = DETOURS.ro_factory.get() else { return -1 };
        let hr = unsafe { h.call(class_id, iid, out) };
        if hr < 0 || out.is_null() || iid.is_null() {
            return hr;
        }
        let obj = unsafe { *out };
        if obj == 0 {
            return hr;
        }
        let got = unsafe { *iid };
        if got == IID_GAMEPAD_STATICS {
            arm(&DETOURS.get_gamepads, slot(obj, 10), get_gamepads as GetVectorView, "IGamepadStatics::get_Gamepads");
            arm(&DETOURS.add_gamepad_added, slot(obj, 6), add_gamepad_added as AddEventHandler, "IGamepadStatics::add_GamepadAdded");
            if COUNTERS.enabled.load(Ordering::Relaxed) & GAMEPAD_BIT == 0
                && let Some(c) = unsafe { first_of(obj, 10) }
            {
                hook_gamepad_item(c);
                release(c);
            }
        } else if got == IID_RAW_STATICS {
            arm(&DETOURS.get_raws, slot(obj, 10), get_raws as GetVectorView, "IRawGameControllerStatics::get_RawGameControllers");
            arm(&DETOURS.add_raw_added, slot(obj, 6), add_raw_added as AddEventHandler, "IRawGameControllerStatics::add_RawGameControllerAdded");
            if COUNTERS.enabled.load(Ordering::Relaxed) & RAW_BIT == 0
                && let Some(c) = unsafe { first_of(obj, 10) }
            {
                hook_raw_item(c);
                release(c);
            }
        } else if got == IID_NAV_STATICS {
            arm(&DETOURS.get_navs, slot(obj, 10), get_navs as GetVectorView, "IUINavigationControllerStatics::get_UINavigationControllers");
            arm(&DETOURS.add_nav_added, slot(obj, 6), add_nav_added as AddEventHandler, "IUINavigationControllerStatics::add_UINavigationControllerAdded");
            if COUNTERS.enabled.load(Ordering::Relaxed) & 4 == 0
                && let Some(c) = unsafe { first_of(obj, 10) }
            {
                hook_nav_item(c);
                release(c);
            }
        } else if got == IID_ARCADE_STATICS && COUNTERS.enabled.load(Ordering::Relaxed) & 8 == 0 {
            if let Some(c) = unsafe { first_of(obj, 10) } {
                if arm(&DETOURS.arcade, slot(c, 7), arcade_reading as GamepadReading, "ArcadeStick.GetCurrentReading") > 0 {
                    COUNTERS.enabled.fetch_or(8, Ordering::Relaxed);
                }
                release(c);
            }
        } else if got == IID_FLIGHT_STATICS && COUNTERS.enabled.load(Ordering::Relaxed) & 16 == 0 {
            if let Some(c) = unsafe { first_of(obj, 10) } {
                if arm(&DETOURS.flight, slot(c, 8), flight_reading as GamepadReading, "FlightStick.GetCurrentReading") > 0 {
                    COUNTERS.enabled.fetch_or(16, Ordering::Relaxed);
                }
                release(c);
            }
        } else if got == IID_WHEEL_STATICS
            && COUNTERS.enabled.load(Ordering::Relaxed) & 32 == 0
            && let Some(c) = unsafe { first_of(obj, 10) }
        {
            if arm(&DETOURS.wheel, slot(c, 13), wheel_reading as GamepadReading, "RacingWheel.GetCurrentReading") > 0 {
                COUNTERS.enabled.fetch_or(32, Ordering::Relaxed);
            }
            release(c);
        }
        hr
    }
}

unsafe fn first_in_view(view: usize) -> Option<usize> {
    if view == 0 {
        return None;
    }
    let size: unsafe extern "system" fn(usize, *mut u32) -> i32 =
        unsafe { std::mem::transmute(slot(view, 7)) };
    let at: unsafe extern "system" fn(usize, u32, *mut usize) -> i32 =
        unsafe { std::mem::transmute(slot(view, 6)) };
    let mut n = 0u32;
    let mut item = 0usize;
    let found = unsafe { size(view, &mut n) } >= 0
        && n > 0
        && unsafe { at(view, 0, &mut item) } >= 0
        && item != 0;
    found.then_some(item)
}

fn hook_gamepad_item(pad: usize) -> usize {
    let k = arm(
        &DETOURS.gamepad,
        slot(pad, 8),
        gamepad_reading as GamepadReading,
        "Gamepad.GetCurrentReading",
    ) + arm(
        &DETOURS.vibration,
        slot(pad, 7),
        put_vibration as PutVibration,
        "Gamepad.Vibration (put)",
    );
    if k > 0 {
        COUNTERS.enabled.fetch_or(GAMEPAD_BIT, Ordering::Relaxed);
        log!("input: Windows.Gaming.Input Gamepad hooked synchronously ({k} methods)");
    }
    k
}

fn hook_raw_item(c: usize) -> usize {
    let k = arm(
        &DETOURS.raw,
        slot(c, 13),
        raw_reading as RawReading,
        "RawGameController.GetCurrentReading",
    );
    if k > 0 {
        COUNTERS.enabled.fetch_or(RAW_BIT, Ordering::Relaxed);
        log!("input: Windows.Gaming.Input RawGameController hooked synchronously ({k} methods)");
    }
    k
}

fn hook_nav_item(c: usize) -> usize {
    let k = arm(
        &DETOURS.nav,
        slot(c, 6),
        nav_reading as GamepadReading,
        "UINavigationController.GetCurrentReading",
    );
    if k > 0 {
        COUNTERS.enabled.fetch_or(4, Ordering::Relaxed);
        log!(
            "input: Windows.Gaming.Input UINavigationController hooked synchronously ({k} methods)"
        );
    }
    k
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_gamepads(this: usize, out: *mut usize) -> i32 {
        let Some(h) = DETOURS.get_gamepads.get() else { return -1 };
        let hr = unsafe { h.call(this, out) };
        if hr >= 0 && !out.is_null() && COUNTERS.enabled.load(Ordering::Relaxed) & GAMEPAD_BIT == 0 {
            let view = unsafe { *out };
            if let Some(c) = unsafe { first_in_view(view) } {
                hook_gamepad_item(c);
                release(c);
            }
        }
        hr
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_raws(this: usize, out: *mut usize) -> i32 {
        let Some(h) = DETOURS.get_raws.get() else { return -1 };
        let hr = unsafe { h.call(this, out) };
        if hr >= 0 && !out.is_null() && COUNTERS.enabled.load(Ordering::Relaxed) & RAW_BIT == 0 {
            let view = unsafe { *out };
            if let Some(c) = unsafe { first_in_view(view) } {
                hook_raw_item(c);
                release(c);
            }
        }
        hr
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn get_navs(this: usize, out: *mut usize) -> i32 {
        let Some(h) = DETOURS.get_navs.get() else { return -1 };
        let hr = unsafe { h.call(this, out) };
        if hr >= 0 && !out.is_null() && COUNTERS.enabled.load(Ordering::Relaxed) & 4 == 0 {
            let view = unsafe { *out };
            if let Some(c) = unsafe { first_in_view(view) } {
                hook_nav_item(c);
                release(c);
            }
        }
        hr
    }
}

unsafe fn add_added_event(
    detour: &OnceLock<GenericDetour<AddEventHandler>>,
    bit: u32,
    iid: [u8; 16],
    hook_item: fn(usize) -> usize,
    this: usize,
    handler: usize,
    token: *mut i64,
) -> i32 {
    let Some(h) = detour.get() else { return -1 };
    if COUNTERS.enabled.load(Ordering::Relaxed) & bit == 0
        && let Some(c) = unsafe { first_of(this, 10) }
    {
        hook_item(c);
        release(c);
    }
    let proxy = wrap_event_handler(handler, iid, hook_item);
    if proxy == 0 {
        return unsafe { h.call(this, handler, token) };
    }
    let hr = unsafe { h.call(this, proxy, token) };
    release(proxy);
    hr
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn add_gamepad_added(this: usize, handler: usize, token: *mut i64) -> i32 {
        unsafe { add_added_event(&DETOURS.add_gamepad_added, GAMEPAD_BIT, IID_EVENT_HANDLER_GAMEPAD, hook_gamepad_item, this, handler, token) }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn add_raw_added(this: usize, handler: usize, token: *mut i64) -> i32 {
        unsafe { add_added_event(&DETOURS.add_raw_added, RAW_BIT, IID_EVENT_HANDLER_RAW, hook_raw_item, this, handler, token) }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn add_nav_added(this: usize, handler: usize, token: *mut i64) -> i32 {
        unsafe { add_added_event(&DETOURS.add_nav_added, 4, IID_EVENT_HANDLER_NAV, hook_nav_item, this, handler, token) }
    }
}

pub fn install() -> usize {
    hook_factory();
    if module("windows.gaming.input.dll").is_none() || both() {
        return 0;
    }
    if COUNTERS.busy.swap(true, Ordering::Relaxed) {
        return 0;
    }
    let spawned = std::thread::Builder::new()
        .name("peerparty-wgi".into())
        .spawn(|| {
            // Its controller lists fill in a moment after it starts (and stay empty until a
            // controller is plugged in): tried for 20 s, then again at the next call.
            let mut n = 0;
            for i in 0..40 {
                if i > 0 {
                    std::thread::sleep(std::time::Duration::from_millis(if i == 1 {
                        300
                    } else {
                        500
                    }));
                }
                n += unsafe { install_on_own_thread() };
                if both() {
                    break;
                }
            }
            if n > 0 {
                log!("input: Windows.Gaming.Input: {n} hooked");
            }
            COUNTERS.busy.store(false, Ordering::Relaxed);
        });
    if spawned.is_err() {
        COUNTERS.busy.store(false, Ordering::Relaxed);
    }
    0
}

/// Controllers changed: the copy's own controllers are learnt again, and what has no
/// controller to hook through yet is tried again (`input::devices_changed`).
pub(super) fn devices_changed() {
    for l in [&GAMEPADS, &NAVS, &RAWS] {
        l.forget();
    }
    *ONE.lock() = None;
    *NAV_ONE.lock() = None;
    MULTI_GAMEPADS.lock().1.clear();
    STAMPS.lock().clear();
    AXES.lock().clear();
    REST.lock().clear();
    RAW_META.clear(release);
    COUNTERS.tried.store(0, Ordering::Relaxed);
}

unsafe fn install_on_own_thread() -> usize {
    let Some(combase) = module("combase.dll") else {
        return 0;
    };
    let (Some(init), Some(uninit), Some(create_string), Some(delete_string), Some(factory)) = (
        proc_addr(combase, c"RoInitialize".as_ptr().cast()),
        proc_addr(combase, c"RoUninitialize".as_ptr().cast()),
        proc_addr(combase, c"WindowsCreateString".as_ptr().cast()),
        proc_addr(combase, c"WindowsDeleteString".as_ptr().cast()),
        proc_addr(combase, c"RoGetActivationFactory".as_ptr().cast()),
    ) else {
        return 0;
    };
    let init: unsafe extern "system" fn(i32) -> i32 = unsafe { std::mem::transmute(init) };
    let uninit: unsafe extern "system" fn() = unsafe { std::mem::transmute(uninit) };
    let create_string: unsafe extern "system" fn(*const u16, u32, *mut usize) -> i32 =
        unsafe { std::mem::transmute(create_string) };
    let delete_string: unsafe extern "system" fn(usize) -> i32 =
        unsafe { std::mem::transmute(delete_string) };
    let factory: unsafe extern "system" fn(usize, *const [u8; 16], *mut usize) -> i32 =
        unsafe { std::mem::transmute(factory) };
    // RO_INIT_MULTITHREADED; undone at the end when it was this call's to undo.
    let inited = unsafe { init(1) } >= 0;
    let n = unsafe { hook_classes(create_string, delete_string, factory) };
    if inited {
        unsafe { uninit() };
    }
    n
}

type CreateString = unsafe extern "system" fn(*const u16, u32, *mut usize) -> i32;
type DeleteString = unsafe extern "system" fn(usize) -> i32;
type Factory = unsafe extern "system" fn(usize, *const [u8; 16], *mut usize) -> i32;

unsafe fn hook_classes(
    create_string: CreateString,
    delete_string: DeleteString,
    factory: Factory,
) -> usize {
    let statics = |class: &str, iid: &[u8; 16]| -> usize {
        let wide: Vec<u16> = class.encode_utf16().collect();
        let mut hs = 0usize;
        if unsafe { create_string(wide.as_ptr(), wide.len() as u32, &mut hs) } < 0 {
            return 0;
        }
        let mut out = 0usize;
        let hr = unsafe { factory(hs, iid, &mut out) };
        unsafe { delete_string(hs) };
        if hr < 0 { 0 } else { out }
    };
    // Each class's statics list its controllers (slot 10); a controller's vtable gives the
    // methods: IGamepad get_Vibration 6, put_Vibration 7, GetCurrentReading 8;
    // IRawGameController GetCurrentReading 13; IUINavigationController 6; IArcadeStick 7;
    // IFlightStick 8; IRacingWheel 13.
    let mut n = 0;
    let mut each = |class: &str, iid: &[u8; 16], bit: u32, hook: &mut dyn FnMut(usize) -> usize| {
        if COUNTERS.enabled.load(Ordering::Relaxed) & bit != 0 {
            return;
        }
        let s = statics(class, iid);
        if s != 0 {
            if bit == GAMEPAD_BIT {
                arm(
                    &DETOURS.get_gamepads,
                    slot(s, 10),
                    get_gamepads as GetVectorView,
                    "IGamepadStatics::get_Gamepads",
                );
                arm(
                    &DETOURS.add_gamepad_added,
                    slot(s, 6),
                    add_gamepad_added as AddEventHandler,
                    "IGamepadStatics::add_GamepadAdded",
                );
            } else if bit == RAW_BIT {
                arm(
                    &DETOURS.get_raws,
                    slot(s, 10),
                    get_raws as GetVectorView,
                    "IRawGameControllerStatics::get_RawGameControllers",
                );
                arm(
                    &DETOURS.add_raw_added,
                    slot(s, 6),
                    add_raw_added as AddEventHandler,
                    "IRawGameControllerStatics::add_RawGameControllerAdded",
                );
            } else if bit == 4 {
                arm(
                    &DETOURS.get_navs,
                    slot(s, 10),
                    get_navs as GetVectorView,
                    "IUINavigationControllerStatics::get_UINavigationControllers",
                );
                arm(
                    &DETOURS.add_nav_added,
                    slot(s, 6),
                    add_nav_added as AddEventHandler,
                    "IUINavigationControllerStatics::add_UINavigationControllerAdded",
                );
            }
        }
        if let Some(c) = unsafe { first_of(s, 10) } {
            let k = hook(c);
            if k > 0 {
                COUNTERS.enabled.fetch_or(bit, Ordering::Relaxed);
            }
            n += k;
            release(c);
        } else if COUNTERS.tried.fetch_or(bit, Ordering::Relaxed) & bit == 0
            && bit & (GAMEPAD_BIT | RAW_BIT) != 0
        {
            log!("input: Windows.Gaming.Input has no {class} connected yet; retried next time");
        }
        release(s);
    };
    each(
        "Windows.Gaming.Input.Gamepad",
        &IID_GAMEPAD_STATICS,
        GAMEPAD_BIT,
        &mut |pad| {
            let k = arm(
                &DETOURS.gamepad,
                slot(pad, 8),
                gamepad_reading as GamepadReading,
                "Gamepad.GetCurrentReading",
            );
            k + arm(
                &DETOURS.vibration,
                slot(pad, 7),
                put_vibration as PutVibration,
                "Gamepad.Vibration (put)",
            )
        },
    );
    each(
        "Windows.Gaming.Input.RawGameController",
        &IID_RAW_STATICS,
        RAW_BIT,
        &mut |c| {
            arm(
                &DETOURS.raw,
                slot(c, 13),
                raw_reading as RawReading,
                "RawGameController.GetCurrentReading",
            )
        },
    );
    each(
        "Windows.Gaming.Input.UINavigationController",
        &IID_NAV_STATICS,
        4,
        &mut |c| {
            arm(
                &DETOURS.nav,
                slot(c, 6),
                nav_reading as GamepadReading,
                "UINavigationController.GetCurrentReading",
            )
        },
    );
    each(
        "Windows.Gaming.Input.ArcadeStick",
        &IID_ARCADE_STATICS,
        8,
        &mut |c| {
            arm(
                &DETOURS.arcade,
                slot(c, 7),
                arcade_reading as GamepadReading,
                "ArcadeStick.GetCurrentReading",
            )
        },
    );
    each(
        "Windows.Gaming.Input.FlightStick",
        &IID_FLIGHT_STATICS,
        16,
        &mut |c| {
            arm(
                &DETOURS.flight,
                slot(c, 8),
                flight_reading as GamepadReading,
                "FlightStick.GetCurrentReading",
            )
        },
    );
    each(
        "Windows.Gaming.Input.RacingWheel",
        &IID_WHEEL_STATICS,
        32,
        &mut |c| {
            arm(
                &DETOURS.wheel,
                slot(c, 13),
                wheel_reading as GamepadReading,
                "RacingWheel.GetCurrentReading",
            )
        },
    );
    n
}

unsafe fn first_of(statics: usize, getter: usize) -> Option<usize> {
    if statics == 0 {
        return None;
    }
    let get: unsafe extern "system" fn(usize, *mut usize) -> i32 =
        unsafe { std::mem::transmute(slot(statics, getter)) };
    let mut view = 0usize;
    if unsafe { get(statics, &mut view) } < 0 || view == 0 {
        return None;
    }
    let size: unsafe extern "system" fn(usize, *mut u32) -> i32 =
        unsafe { std::mem::transmute(slot(view, 7)) };
    let at: unsafe extern "system" fn(usize, u32, *mut usize) -> i32 =
        unsafe { std::mem::transmute(slot(view, 6)) };
    let mut n = 0u32;
    let mut item = 0usize;
    let found = unsafe { size(view, &mut n) } >= 0
        && n > 0
        && unsafe { at(view, 0, &mut item) } >= 0
        && item != 0;
    release(view);
    found.then_some(item)
}

pub fn hooked() -> usize {
    (COUNTERS.enabled.load(Ordering::Relaxed) & (GAMEPAD_BIT | RAW_BIT)).count_ones() as usize
}

/// For the 30-second summary: whether its reads are watched.
pub(super) fn status() -> &'static str {
    match (module("windows.gaming.input.dll").is_some(), hooked()) {
        (false, _) => "not loaded",
        (true, 0) => "loaded, NOT hooked (its reads reach every controller)",
        (true, 1) => "loaded, partly hooked",
        _ => "hooked",
    }
}

pub fn hidden() {
    AXES.lock().clear();
}

/// Converts XInput `wButtons` to `Windows.Gaming.Input.GamepadButtons` (GameInput's
/// `GameInputGamepadButtons` are the same bits).
pub(super) fn wgi_buttons(xinput: u16) -> u32 {
    const MAP: [(u16, u32); 14] = [
        (0x0010, 0x0001), // Start -> Menu
        (0x0020, 0x0002), // Back -> View
        (0x1000, 0x0004), // A
        (0x2000, 0x0008), // B
        (0x4000, 0x0010), // X
        (0x8000, 0x0020), // Y
        (0x0001, 0x0040), // DPadUp
        (0x0002, 0x0080), // DPadDown
        (0x0004, 0x0100), // DPadLeft
        (0x0008, 0x0200), // DPadRight
        (0x0100, 0x0400), // LeftShoulder
        (0x0200, 0x0800), // RightShoulder
        (0x0040, 0x1000), // LeftThumbstick
        (0x0080, 0x2000), // RightThumbstick
    ];
    MAP.iter()
        .filter(|(x, _)| xinput & x != 0)
        .fold(0, |acc, (_, w)| acc | w)
}

/// Writes `VirtualPad` into a 64-byte `Windows.Gaming.Input.GamepadReading` (bytes 8..64,
/// leaving `Timestamp` at 0..8 intact).
/// Layout: `u64 Timestamp` (0), `u32 Buttons` (8), 4B pad (12), `f64 LeftTrigger` (16),
/// `f64 RightTrigger` (24), `f64 LeftThumbstickX` (32), `f64 LeftThumbstickY` (40),
/// `f64 RightThumbstickX` (48), `f64 RightThumbstickY` (56).
pub(super) fn pack_wgi_gamepad(pad: &VirtualPad, out: &mut [u8; 64]) {
    out[8..64].fill(0);
    if !pad.connected {
        return;
    }
    let btns = wgi_buttons(pad.xinput_buttons());
    out[8..12].copy_from_slice(&btns.to_le_bytes());
    let lt = f64::from(pad.left_trigger) / 255.0;
    let rt = f64::from(pad.right_trigger) / 255.0;
    let lx = (f64::from(pad.thumb_lx) / 32767.0).clamp(-1.0, 1.0);
    let ly = (f64::from(pad.thumb_ly) / 32767.0).clamp(-1.0, 1.0);
    let rx = (f64::from(pad.thumb_rx) / 32767.0).clamp(-1.0, 1.0);
    let ry = (f64::from(pad.thumb_ry) / 32767.0).clamp(-1.0, 1.0);
    for (i, v) in [lt, rt, lx, ly, rx, ry].into_iter().enumerate() {
        out[16 + i * 8..24 + i * 8].copy_from_slice(&v.to_le_bytes());
    }
}

/// Port `port`'s controller as a gamepad reads it now: a real XInput pad read in this
/// process (not the session's copy of it, a tick or two behind), else the session's; a
/// HID pad the game reads natively isn't echoed here too.
fn own_pad_at(snap: &peerparty_protocol::input_shm::InputSnapshot, port: usize) -> VirtualPad {
    super::own_pad_at(snap, port)
        .filter(|p| p.xinput_slot.is_some() || !super::own_hid_read(p.hid_key))
        .unwrap_or_default()
}

fn own_pad(snap: &peerparty_protocol::input_shm::InputSnapshot) -> VirtualPad {
    own_pad_at(snap, 0)
}

/// Multi-pad mapping from `IGamepad` COM object `this` -> `(port, last_read)` when a
/// split-screen instance has >1 controllers assigned.
static MULTI_GAMEPADS: traced::Mutex<(u64, Vec<(usize, usize, std::time::Instant)>)> =
    traced::Mutex::new("input.wgi.multi_gamepads", (0, Vec::new()));

fn assign_multi_gamepad(this: usize, port_count: usize, now: std::time::Instant) -> Option<usize> {
    let stamp = super::seat_stamp();
    let mut g = MULTI_GAMEPADS.lock();
    if g.0 != stamp {
        g.0 = stamp;
        g.1.clear();
    }
    g.1.retain(|(_, _, t)| now.saturating_duration_since(*t) < std::time::Duration::from_secs(2));
    if let Some((_, port, t)) = g.1.iter_mut().find(|(p, _, _)| *p == this) {
        *t = now;
        return (*port < port_count).then_some(*port);
    }
    if let Some(free) = (0..port_count).find(|port| !g.1.iter().any(|(_, used, _)| used == port)) {
        g.1.push((this, free, now));
        return Some(free);
    }
    None
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn gamepad_reading(this: usize, out: *mut u8) -> i32 {
        let Some(h) = DETOURS.gamepad.get() else { return -1 };
        let hr = unsafe { h.call(this, out) };
        if hr < 0 || out.is_null() {
            return hr;
        }
        match policy() {
            Policy::PassThrough => {}
            Policy::BlockAll => {
                // GamepadReading: Timestamp (u64, kept), Buttons (u32), pad, six doubles.
                unsafe { std::ptr::write_bytes(out.add(8), 0, 56) };
            }
            Policy::Virtual(snap) => {
                COUNTERS.reads.fetch_add(1, Ordering::Relaxed);
                super::first_use(&super::API_USAGE.wgi, "Windows.Gaming.Input gamepads (its own controllers, the others at rest)");
                let buf = unsafe { &mut *(out as *mut [u8; 64]) };
                let count = snap.effective_pad_count();
                let pad = if count > 1 {
                    match assign_multi_gamepad(this, count, std::time::Instant::now()) {
                        Some(port) => own_pad_at(&snap, port),
                        None => VirtualPad::default(),
                    }
                } else {
                    let real_buttons = u32::from_le_bytes(buf[8..12].try_into().unwrap());
                    match GAMEPADS.is(this) {
                        Some(false) => VirtualPad::default(),
                        Some(true) => {
                            let own = own_pad(&snap);
                            let own_btns = wgi_buttons(own.xinput_buttons());
                            if real_buttons != 0 || own_btns != 0 {
                                GAMEPADS.learn(this, real_buttons, own_btns);
                            }
                            own
                        }
                        None => {
                            let one = the_one(this, std::time::Instant::now());
                            if !one && real_buttons == 0 {
                                VirtualPad::default()
                            } else {
                                let own = own_pad(&snap);
                                if real_buttons != 0 {
                                    GAMEPADS.learn(this, real_buttons, wgi_buttons(own.xinput_buttons()));
                                }
                                if GAMEPADS.is(this).unwrap_or(one) { own } else { VirtualPad::default() }
                            }
                        }
                    }
                };
                let real_ts = u64::from_le_bytes(buf[0..8].try_into().unwrap());
                buf[0..8].copy_from_slice(&stamp(this, &pad, real_ts).to_le_bytes());
                pack_wgi_gamepad(&pad, buf);
            }
        }
        hr
    }
}

/// Each gamepad's last reading handed out: (gamepad, what it said, its timestamp).
static STAMPS: traced::Mutex<Vec<(usize, VirtualPad, u64)>> =
    traced::Mutex::new("input.wgi.stamps", Vec::new());

/// The timestamp for gamepad `this`'s reading of `pad`: a new one whenever what it says
/// changed, else the last one. The real timestamp is the real pad's, which moves only
/// when that pad does; a game that skips readings whose timestamp didn't move kept the
/// copy's stick where it was until the pad underneath moved, which could be another
/// player's.
fn stamp(this: usize, pad: &VirtualPad, real_ts: u64) -> u64 {
    let mut stamps = STAMPS.lock();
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
    match stamps.iter_mut().find(|(p, _, _)| *p == this) {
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
    }
}

/// Consecutive mismatched reads before a learnt WGI object is forgotten and re-learnt
/// (guards against two players pressing the same button at the exact same moment).
const LEARNER_DISAGREES: u32 = 15;

/// The copy's own physical controller among one class's objects, learnt for one seat
/// (`super::seat_stamp`): the one whose buttons went down with the copy's controller's,
/// verified against ongoing reads so a coincidence self-corrects.
pub(super) struct Learner {
    what: &'static str,
    /// Lock-free seqlock mirror of `learnt`: odd `cached_gen` while updating, `cached_this == 0` when unlearnt.
    cached_gen: AtomicU32,
    cached_stamp: AtomicU64,
    cached_this: AtomicUsize,
    learnt: Mutex<Option<(u64, usize, u32)>>,
}

impl Learner {
    const fn new(what: &'static str) -> Self {
        Learner {
            what,
            cached_gen: AtomicU32::new(0),
            cached_stamp: AtomicU64::new(0),
            cached_this: AtomicUsize::new(0),
            learnt: Mutex::new(None),
        }
    }

    fn write_cache(&self, stamp: u64, this: usize) {
        self.cached_gen.fetch_add(1, Ordering::AcqRel);
        self.cached_stamp.store(stamp, Ordering::Relaxed);
        self.cached_this.store(this, Ordering::Relaxed);
        self.cached_gen.fetch_add(1, Ordering::Release);
    }

    /// Object `this` read `real` buttons while the copy's controller has `own` down.
    fn learn(&self, this: usize, real: u32, own: u32) {
        let stamp = super::seat_stamp();
        let mut l = self.learnt.lock();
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
    fn is(&self, this: usize) -> Option<bool> {
        let g1 = self.cached_gen.load(Ordering::Acquire);
        if g1 & 1 == 0 {
            let d = self.cached_this.load(Ordering::Relaxed);
            let s = self.cached_stamp.load(Ordering::Relaxed);
            std::sync::atomic::fence(Ordering::Acquire);
            if self.cached_gen.load(Ordering::Relaxed) == g1 {
                return (d != 0 && s == super::seat_stamp()).then_some(d == this);
            }
        }
        let l = *self.learnt.lock();
        l.filter(|(s, _, _)| *s == super::seat_stamp())
            .map(|(_, d, _)| d == this)
    }

    fn forget(&self) {
        let mut l = self.learnt.lock();
        *l = None;
        self.write_cache(0, 0);
    }
}

static GAMEPADS: Learner = Learner::new("gamepad");
static NAVS: Learner = Learner::new("UI navigation controller");
static RAWS: Learner = Learner::new("raw controller");

/// The gamepad or UI navigation controller that carries a split-screen copy's controller,
/// and when it was last read.
static ONE: traced::Mutex<Option<(usize, std::time::Instant)>> =
    traced::Mutex::new("input.wgi.one", None);
static NAV_ONE: traced::Mutex<Option<(usize, std::time::Instant)>> =
    traced::Mutex::new("input.wgi.nav_one", None);

/// Whether controller `this` in `slot` is the one standing in for the copy's controller:
/// Windows lists every pad connected to the PC, and each answering with it would be a
/// second controller. The first one read takes it, and another once it hasn't been read
/// for two seconds (the game let it go).
fn stand_in(
    slot: &traced::Mutex<Option<(usize, std::time::Instant)>>,
    this: usize,
    now: std::time::Instant,
) -> bool {
    let mut one = slot.lock();
    match *one {
        Some((p, _)) if p == this => {}
        Some((_, t)) if now.duration_since(t) < std::time::Duration::from_secs(2) => return false,
        _ => {}
    }
    *one = Some((this, now));
    true
}

fn the_one(this: usize, now: std::time::Instant) -> bool {
    stand_in(&ONE, this, now)
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn raw_reading(
        this: usize,
        n_buttons: u32,
        buttons: *mut u8,
        n_switches: u32,
        switches: *mut i32,
        n_axes: u32,
        axes: *mut f64,
        timestamp: *mut u64,
    ) -> i32 {
        let Some(h) = DETOURS.raw.get() else { return -1 };
        let hr = unsafe { h.call(this, n_buttons, buttons, n_switches, switches, n_axes, axes, timestamp) };
        if hr < 0 {
            return hr;
        }
        let p = policy();
        if matches!(p, Policy::PassThrough) {
            if !axes.is_null()
                && n_axes > 0
                && n_axes <= 64
                && let Some(mut rest) = REST.try_lock()
            {
                let now = unsafe { std::slice::from_raw_parts(axes, n_axes as usize) };
                if !rest.iter().any(|(c, _)| *c == this) && rest.len() < 16 {
                    rest.push((this, vec![Rest::default(); now.len()]));
                }
                if let Some((_, r)) = rest.iter_mut().find(|(c, r)| *c == this && r.len() == now.len()) {
                    for (r, v) in r.iter_mut().zip(now) {
                        r.saw(*v);
                    }
                }
            }
            return hr;
        }
        if let Policy::Virtual(snap) = p {
            super::first_use(&super::API_USAGE.wgi_raw, "Windows.Gaming.Input raw controllers (its own reads as it is, the others at rest)");
            if snap.any_pad_connected() {
                // Deterministic match first across ALL 0..8 assigned pads: check `wgi_id`
                // (including >4 Xbox/GIP overflow pads) AND `hid_inst` from `NonRoamableId`.
                // Only reject deterministically when every connected pad has a `wgi_id` AND
                // `meta.wgi_id != 0` — serial-keyed HID pads carry `hid_key != hid_inst` and
                // mixed multi-pad seats must fall through to `RAWS.learn`.
                let mut deterministic_reject = false;
                if let Some(meta) = raw_meta_of(this)
                    && (meta.wgi_id != 0 || meta.hid_inst != 0)
                {
                    if snap.port_for_wgi(meta.wgi_id).is_some() || snap.port_for_hid(meta.hid_inst).is_some() {
                        crate::log_throttled!(1, |_| {
                            log!("input: Windows.Gaming.Input raw controller {this:#x} ({:04x}:{:04x}) matched this copy deterministically via NonRoamableId", meta.vid, meta.pid);
                        });
                        return hr;
                    }
                    let all_wgi_ident = meta.wgi_id != 0
                        && (0..snap.effective_pad_count()).all(|i| snap.pad_at(i).is_none_or(|p| !p.connected || p.wgi_id != 0));
                    if all_wgi_ident {
                        deterministic_reject = true;
                    }
                }
                if !deterministic_reject {
                    // Fallback correlation when `hid_key == 0` or `NonRoamableId` is non-HID:
                    // combine button count, D-pad/switch state, and stick-deflection bit so
                    // sticks/d-pad learn too and two players pressing different inputs don't collide.
                    let pad = own_pad(&snap);
                    let own_btns = pad.xinput_buttons();
                    let own_down = (wgi_buttons(own_btns) & !0x03C0).count_ones(); // non-dpad buttons
                    let own_dpad = u32::from((own_btns & 0x000F) != 0);
                    let own_axis = u32::from(
                        pad.thumb_lx.unsigned_abs() > 14_000
                            || pad.thumb_ly.unsigned_abs() > 14_000
                            || pad.thumb_rx.unsigned_abs() > 14_000
                            || pad.thumb_ry.unsigned_abs() > 14_000,
                    );
                    let own_sig = (own_down & 0x3F) | (own_dpad << 8) | (own_axis << 9);

                    let real_down = if buttons.is_null() || n_buttons > 1024 {
                        0
                    } else {
                        unsafe { std::slice::from_raw_parts(buttons, n_buttons as usize) }.iter().filter(|b| **b != 0).count() as u32
                    };
                    let real_dpad = if switches.is_null() || n_switches == 0 || n_switches > 16 {
                        0
                    } else {
                        u32::from(unsafe { std::slice::from_raw_parts(switches, n_switches as usize) }.iter().any(|&s| s != 0))
                    };
                    let real_axis = if axes.is_null() || n_axes == 0 || n_axes > 64 {
                        0
                    } else {
                        let s = unsafe { std::slice::from_raw_parts(axes, n_axes as usize) };
                        u32::from(s.iter().take(4).any(|&v| (v - 0.5).abs() > 0.42))
                    };
                    let real_sig = (real_down & 0x3F) | (real_dpad << 8) | (real_axis << 9);
                    if own_sig != 0 || real_sig != 0 {
                        RAWS.learn(this, real_sig, own_sig);
                    }
                    if RAWS.is(this) == Some(true) {
                        return hr;
                    }
                }
            }
        }
        if !buttons.is_null() {
            unsafe { std::ptr::write_bytes(buttons, 0, n_buttons as usize) };
        }
        if !switches.is_null() {
            unsafe { std::ptr::write_bytes(switches, 0, n_switches as usize) };
        }
        if !axes.is_null() && n_axes > 0 && n_axes <= 64 {
            let now = unsafe { std::slice::from_raw_parts_mut(axes, n_axes as usize) };
            // Both read under their locks (AXES, then REST) rather than copied out: a held
            // controller is polled every frame.
            let mut held = AXES.lock();
            let at = match held.iter().position(|(c, _)| *c == this) {
                Some(i) if held[i].1.len() == now.len() => i,
                Some(i) => {
                    // Pointer reused for a controller with a different axis count: refresh
                    // the baseline instead of leaking live axes.
                    held[i].1 = now.to_vec();
                    i
                }
                None => {
                    // A game that makes a new controller object for each read can't grow the
                    // list without end: the oldest goes.
                    if held.len() >= MAX_HELD_RAW {
                        held.remove(0);
                    }
                    held.push((this, now.to_vec()));
                    held.len() - 1
                }
            };
            let at_open = &held[at].1;
            let rest = REST.lock();
            let learnt = rest.iter().find(|(c, r)| *c == this && r.len() == now.len()).map(|(_, r)| r);
            for (i, v) in now.iter_mut().enumerate() {
                *v = held_axis(learnt.and_then(|r| r[i].rest()), at_open[i]);
            }
        }
        hr
    }
}

crate::sys::ffi::ffi_fn! {
    /// `Gamepad.Vibration = ...` in split screen: the copy's own controller shakes, no
    /// other: its physical gamepad once learnt, else its XInput slot (a virtual pad's
    /// player has nothing to shake).
    unsafe extern "system" fn put_vibration(this: usize, v: Vibration) -> i32 {
        let Some(h) = DETOURS.vibration.get() else { return 0 };
        let Policy::Virtual(snap) = super::topology() else { return unsafe { h.call(this, v) } };
        let motor = |x: f64| (x.clamp(0.0, 1.0) * 65535.0) as u16;
        if snap.effective_pad_count() > 1 {
            let port = {
                let g = MULTI_GAMEPADS.lock();
                if g.0 == super::seat_stamp() {
                    g.1.iter().find(|(p, _, _)| *p == this).map(|(_, port, _)| *port)
                } else {
                    None
                }
            };
            if let Some(port) = port
                && let Some(pad) = snap.pad_at(port)
                && let Some(k) = pad.xinput_slot.filter(|_| pad.connected && super::policy() != Policy::BlockAll)
            {
                super::real_xinput_vibrate(k.into(), motor(v.left), motor(v.right));
            }
            return 0;
        }
        match GAMEPADS.is(this) {
            Some(true) => return unsafe { h.call(this, v) },
            // Explicitly another player's gamepad: never overwrite this copy's rumble.
            Some(false) => return 0,
            None => {}
        }
        if let Some(k) = snap.pad.xinput_slot.filter(|_| snap.pad.connected && super::policy() != Policy::BlockAll) {
            super::real_xinput_vibrate(k.into(), motor(v.left), motor(v.right));
        }
        crate::log_throttled!(1, |_| {
            log!("input: Windows.Gaming.Input vibration on a gamepad not learnt as this copy's: sent to its own XInput controller instead, if it has one");
        });
        0
    }
}

crate::sys::ffi::ffi_fn! {
    /// UINavigationReading: Timestamp (u64), RequiredButtons (u32), OptionalButtons (u32).
    /// The copy's own controller navigates (its physical one once learnt, else the first
    /// read, from the copy's controller); the others read no buttons.
    unsafe extern "system" fn nav_reading(this: usize, out: *mut u8) -> i32 {
        let Some(h) = DETOURS.nav.get() else { return -1 };
        let hr = unsafe { h.call(this, out) };
        if hr < 0 || out.is_null() {
            return hr;
        }
        match policy() {
            Policy::PassThrough => {}
            Policy::BlockAll => unsafe { std::ptr::write_bytes(out.add(8), 0, 8) },
            Policy::Virtual(snap) => {
                let buf = unsafe { &mut *(out as *mut [u8; 16]) };
                let real_req = u32::from_le_bytes(buf[8..12].try_into().unwrap());
                let real_opt = u32::from_le_bytes(buf[12..16].try_into().unwrap());
                let real_mask = (real_req & 0xffff) | (real_opt << 16);
                let (req, opt) = if !snap.pad.connected {
                    (0, 0)
                } else {
                    match NAVS.is(this) {
                        Some(false) => (0, 0),
                        Some(true) => {
                            let own = nav_buttons(own_pad(&snap).xinput_buttons());
                            let own_mask = (own.0 & 0xffff) | (own.1 << 16);
                            if real_mask != 0 || own_mask != 0 {
                                NAVS.learn(this, real_mask, own_mask);
                            }
                            own
                        }
                        None => {
                            let one = nav_one(this, std::time::Instant::now());
                            if !one && real_mask == 0 {
                                (0, 0)
                            } else {
                                let own = nav_buttons(own_pad(&snap).xinput_buttons());
                                if real_mask != 0 {
                                    NAVS.learn(this, real_mask, (own.0 & 0xffff) | (own.1 << 16));
                                }
                                if NAVS.is(this).unwrap_or(one) { own } else { (0, 0) }
                            }
                        }
                    }
                };
                buf[8..12].copy_from_slice(&req.to_le_bytes());
                buf[12..16].copy_from_slice(&opt.to_le_bytes());
            }
        }
        hr
    }
}

/// The UI navigation controller standing in for the copy's until its own is learnt.
fn nav_one(this: usize, now: std::time::Instant) -> bool {
    stand_in(&NAV_ONE, this, now)
}

/// XInput buttons as UI navigation's (required, optional): Menu, View, Accept (A),
/// Cancel (B), the d-pad; Context1/2 (X, Y), PageUp/Down (the shoulders).
pub(super) fn nav_buttons(b: u16) -> (u32, u32) {
    const REQ: [(u16, u32); 8] = [
        (0x0010, 1),
        (0x0020, 2),
        (0x1000, 4),
        (0x2000, 8),
        (0x0001, 16),
        (0x0002, 32),
        (0x0004, 64),
        (0x0008, 128),
    ];
    const OPT: [(u16, u32); 4] = [(0x4000, 1), (0x8000, 2), (0x0100, 16), (0x0200, 32)];
    let pick = |map: &[(u16, u32)]| {
        map.iter()
            .filter(|(x, _)| b & x != 0)
            .fold(0, |acc, (_, w)| acc | w)
    };
    (pick(&REQ), pick(&OPT))
}

/// A reading of a specialised controller class (arcade stick, flight stick, racing wheel):
/// at rest while the overlay has the controllers (`BlockAll`), or in split screen when
/// this copy doesn't own a wheel or native HID controller; passes through for a copy
/// that was assigned one.
fn at_rest(
    h: &GenericDetour<GamepadReading>,
    this: usize,
    out: *mut u8,
    is_wheel: bool,
    rest: impl FnOnce(*mut u8),
) -> i32 {
    let hr = unsafe { h.call(this, out) };
    if hr >= 0 && !out.is_null() {
        let hold = match policy() {
            Policy::PassThrough => false,
            Policy::BlockAll => true,
            Policy::Virtual(snap) => {
                if is_wheel && snap.wheel.connected {
                    false
                } else {
                    !(snap.pad.connected && snap.pad.hid_key != 0)
                }
            }
        };
        if hold {
            super::first_use(
                &super::API_USAGE.wgi_other,
                "Windows.Gaming.Input arcade sticks, flight sticks or wheels (held at rest when not assigned to this copy)",
            );
            rest(out);
        }
    }
    hr
}

crate::sys::ffi::ffi_fn! {
    /// ArcadeStickReading: Timestamp, Buttons.
    unsafe extern "system" fn arcade_reading(this: usize, out: *mut u8) -> i32 {
        DETOURS.arcade.get().map_or(-1, |h| at_rest(h, this, out, false, |o| unsafe { std::ptr::write_bytes(o.add(8), 0, 4) }))
    }
}

crate::sys::ffi::ffi_fn! {
    /// FlightStickReading: Timestamp, Buttons, HatSwitch (0: centre), Roll, Pitch, Yaw,
    /// Throttle (doubles; 0 is centred, and the throttle closed).
    unsafe extern "system" fn flight_reading(this: usize, out: *mut u8) -> i32 {
        DETOURS.flight.get().map_or(-1, |h| at_rest(h, this, out, false, |o| unsafe { std::ptr::write_bytes(o.add(8), 0, 40) }))
    }
}

crate::sys::ffi::ffi_fn! {
    /// RacingWheelReading: Timestamp, Buttons, PatternShifterGear (kept), Wheel, Throttle,
    /// Brake, Clutch, Handbrake (doubles: wheel centred, pedals up).
    unsafe extern "system" fn wheel_reading(this: usize, out: *mut u8) -> i32 {
        DETOURS.wheel.get().map_or(-1, |h| {
            at_rest(h, this, out, true, |o| unsafe {
                std::ptr::write_bytes(o.add(8), 0, 4);
                std::ptr::write_bytes(o.add(16), 0, 40);
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_navigation_reads_the_pad() {
        assert_eq!(
            nav_buttons(0x1000 | 0x0001 | 0x0010),
            (4 | 16 | 1, 0),
            "A, up, Start: Accept, Up, Menu"
        );
        assert_eq!(
            nav_buttons(0x4000 | 0x0200),
            (0, 1 | 32),
            "X, RB: Context1, PageDown"
        );
        assert_eq!(size_of::<Vibration>(), 32);
    }

    /// The first controller of `class` (its statics `iid`), AddRef'd; None without one.
    fn first(class: &str, iid: &[u8; 16]) -> Option<usize> {
        let combase = module("combase.dll")?;
        let get = |n: &std::ffi::CStr| proc_addr(combase, n.as_ptr().cast());
        let init: unsafe extern "system" fn(i32) -> i32 =
            unsafe { std::mem::transmute(get(c"RoInitialize")?) };
        let create_string: CreateString =
            unsafe { std::mem::transmute(get(c"WindowsCreateString")?) };
        let delete_string: DeleteString =
            unsafe { std::mem::transmute(get(c"WindowsDeleteString")?) };
        let factory: Factory = unsafe { std::mem::transmute(get(c"RoGetActivationFactory")?) };
        unsafe { init(1) };
        let wide: Vec<u16> = class.encode_utf16().collect();
        let mut hs = 0usize;
        if unsafe { create_string(wide.as_ptr(), wide.len() as u32, &mut hs) } < 0 {
            return None;
        }
        let mut s = 0usize;
        let hr = unsafe { factory(hs, iid, &mut s) };
        unsafe { delete_string(hs) };
        if hr < 0 {
            return None;
        }
        let c = unsafe { first_of(s, 10) };
        release(s);
        c
    }

    /// With a gamepad connected, the hooks sit where Windows' metadata puts the methods:
    /// a gamepad's and its UI navigation controller's readings, and a vibration (a
    /// struct passed by value, which x86 and x64 pass differently), all go through them
    /// to the real ones.
    #[test]
    fn hooks_sit_where_the_metadata_says() {
        let wide: Vec<u16> = "Windows.Gaming.Input.dll"
            .encode_utf16()
            .chain(Some(0))
            .collect();
        unsafe { windows_sys::Win32::System::LibraryLoader::LoadLibraryW(wide.as_ptr()) };
        install();
        let until = std::time::Instant::now() + std::time::Duration::from_millis(1500);
        // Both reads hooked, and the pass that hooked them done: it goes on to the UI
        // navigation controller after them.
        while (!both() || COUNTERS.busy.load(Ordering::Relaxed))
            && std::time::Instant::now() < until
        {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let Some(pad) = first("Windows.Gaming.Input.Gamepad", &IID_GAMEPAD_STATICS) else {
            crate::skip("no gamepad connected");
            return;
        };
        assert!(
            DETOURS.gamepad.get().is_some() && DETOURS.vibration.get().is_some(),
            "gamepad reading and vibration hooked"
        );
        let read: GamepadReading = unsafe { std::mem::transmute(slot(pad, 8)) };
        let mut r = [0u8; 64];
        assert!(unsafe { read(pad, r.as_mut_ptr()) } >= 0);
        let vibrate: PutVibration = unsafe { std::mem::transmute(slot(pad, 7)) };
        assert!(
            unsafe { vibrate(pad, Vibration::default()) } >= 0,
            "no vibration, through the hook"
        );
        // get_Vibration (slot 6) reads back what was put.
        let get: unsafe extern "system" fn(usize, *mut Vibration) -> i32 =
            unsafe { std::mem::transmute(slot(pad, 6)) };
        let mut v = Vibration {
            left: 9.0,
            ..Default::default()
        };
        assert!(unsafe { get(pad, &mut v) } >= 0);
        assert_eq!(v.left, 0.0);
        release(pad);
        if let Some(nav) = first(
            "Windows.Gaming.Input.UINavigationController",
            &IID_NAV_STATICS,
        ) {
            assert!(DETOURS.nav.get().is_some(), "UI navigation hooked");
            let read: GamepadReading = unsafe { std::mem::transmute(slot(nav, 6)) };
            let mut r = [0u8; 16];
            assert!(unsafe { read(nav, r.as_mut_ptr()) } >= 0);
            release(nav);
        }
    }

    #[test]
    fn a_learnt_controller_is_the_copys_until_its_seat_changes() {
        let l = Learner::new("test");
        assert_eq!(l.is(0xA), None, "none learnt");
        l.learn(0xA, 4, 8);
        assert_eq!(l.is(0xA), None, "other buttons");
        l.learn(0xA, 4, 4);
        assert_eq!((l.is(0xA), l.is(0xB)), (Some(true), Some(false)));
        // Persistent disagreements forget the wrongly learnt object so the real one can take over.
        for _ in 0..LEARNER_DISAGREES {
            l.learn(0xA, 0, 8);
        }
        assert_eq!(l.is(0xA), None, "forgotten after persistent disagrees");
        l.learn(0xB, 8, 8);
        assert_eq!((l.is(0xA), l.is(0xB)), (Some(false), Some(true)));
        l.forget();
        assert_eq!(l.is(0xA), None);
    }

    #[test]
    fn a_raw_axis_held_back_reads_its_rest() {
        let mut stick = Rest::default();
        let mut trigger = Rest::default();
        for i in 0..200 {
            stick.saw(if i % 10 == 0 { 0.9 } else { 0.5 });
            trigger.saw(0.0);
        }
        assert_eq!(stick.rest(), Some(0.5));
        assert_eq!(trigger.rest(), Some(0.0));
        assert_eq!(Rest::default().rest(), None, "not seen enough");
        assert_eq!(
            held_axis(Some(0.5), 0.0),
            0.5,
            "a stick held hard left at opening"
        );
        assert_eq!(held_axis(None, 0.58), 0.5);
        assert_eq!(held_axis(None, 1.0), 1.0);
        let mut busy = Rest::default();
        for _ in 0..70_000 {
            busy.saw(0.25);
        }
        assert_eq!(busy.rest(), Some(0.25), "counts halve rather than overflow");
    }

    #[test]
    fn one_gamepad_carries_the_controller() {
        let t0 = std::time::Instant::now();
        let later = |ms| t0 + std::time::Duration::from_millis(ms);
        *ONE.lock() = None;
        assert!(the_one(0xA0, t0), "the first read takes it");
        assert!(!the_one(0xB0, later(10)), "another pad: at rest");
        assert!(the_one(0xA0, later(20)));
        assert!(!the_one(0xB0, later(1500)));
        assert!(the_one(0xB0, later(3600)), "the first one let go");
        assert!(!the_one(0xA0, later(3610)));
    }

    /// A reading gets a new timestamp whenever what it says changes, whatever the real
    /// pad underneath does.
    #[test]
    fn a_changed_reading_gets_a_new_timestamp() {
        let pad = |lx| VirtualPad {
            connected: true,
            thumb_lx: lx,
            ..Default::default()
        };
        assert_eq!(stamp(0x51, &pad(0), 100), 100, "the first: the real one");
        assert_eq!(stamp(0x51, &pad(0), 100), 100, "unchanged");
        assert_eq!(
            stamp(0x51, &pad(9000), 100),
            101,
            "the stick moved, the real pad didn't"
        );
        assert_eq!(stamp(0x51, &pad(0), 100), 102, "and back");
        assert_eq!(
            stamp(0x51, &pad(0), 500),
            102,
            "the real pad moved, the reading didn't"
        );
        assert_eq!(
            stamp(0x51, &pad(5), 500),
            500,
            "a later real timestamp is kept"
        );
        assert_eq!(stamp(0x52, &pad(5), 7), 7, "each gamepad on its own");
    }

    #[test]
    fn wgi_gamepad_packs_virtual_pad() {
        let pad = VirtualPad {
            connected: true,
            buttons: 0x1000 | 0x0010, // A + Start
            left_trigger: 255,
            right_trigger: 0,
            thumb_lx: 32767,
            thumb_ly: -32767,
            thumb_rx: 0,
            thumb_ry: 0,
            packet_number: 1,
            ..Default::default()
        };
        let mut buf = [0u8; 64];
        buf[0..8].copy_from_slice(&0x1234_5678u64.to_le_bytes());
        pack_wgi_gamepad(&pad, &mut buf);
        assert_eq!(
            u64::from_le_bytes(buf[0..8].try_into().unwrap()),
            0x1234_5678,
            "timestamp preserved"
        );
        assert_eq!(
            u32::from_le_bytes(buf[8..12].try_into().unwrap()),
            0x0001 | 0x0004,
            "Menu | A"
        );
        assert!((f64::from_le_bytes(buf[16..24].try_into().unwrap()) - 1.0).abs() < 1e-6);
        assert!((f64::from_le_bytes(buf[32..40].try_into().unwrap()) - 1.0).abs() < 1e-6);
        assert!((f64::from_le_bytes(buf[40..48].try_into().unwrap()) + 1.0).abs() < 1e-6);
    }

    #[test]
    fn non_roamable_id_maps_to_same_hid_instance_key() {
        let path = r"\\?\HID#VID_045E&PID_028E&IG_00#7&12345678&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        let want = peerparty_protocol::input_shm::hid_instance_key(0x045e, 0x028e, path).unwrap();
        assert_eq!(hid_key_from_non_roamable(0x045e, 0x028e, path), want);
        assert_eq!(
            hid_key_from_non_roamable(
                0x045e,
                0x028e,
                r"HID\VID_045E&PID_028E&IG_00\7&12345678&0&0000"
            ),
            want
        );
        assert_eq!(
            hid_key_from_non_roamable(0x045e, 0x028e, r"USB\VID_045E&PID_028E\1234"),
            0
        );
    }

    #[test]
    fn raw_meta_cache_detects_pointer_reuse_via_weak_ref() {
        use std::cell::RefCell;
        use std::collections::HashMap;

        struct MockWeak {
            refs: usize,
            alive: bool,
        }

        let weaks: RefCell<HashMap<usize, MockWeak>> = RefCell::new(HashMap::new());
        let next_wr = RefCell::new(100usize);
        let queries = RefCell::new(0usize);
        let current_meta = RefCell::new(Some(RawMeta {
            vid: 0x045e,
            pid: 0x028e,
            wgi_id: 111,
            hid_inst: 1,
        }));
        let cache = RawMetaCache::new();

        let lookup = |raw: usize, give_weak: bool| {
            cache.get_or_query(
                raw,
                |wr| weaks.borrow_mut().get_mut(&wr).unwrap().refs += 1,
                |wr| weaks.borrow().get(&wr).is_some_and(|w| w.alive),
                |wr| {
                    let mut map = weaks.borrow_mut();
                    let w = map.get_mut(&wr).unwrap();
                    assert!(w.refs > 0, "double release of weak ref {wr}");
                    w.refs -= 1;
                },
                |_| {
                    if !give_weak {
                        return 0;
                    }
                    let id = *next_wr.borrow();
                    *next_wr.borrow_mut() += 1;
                    weaks.borrow_mut().insert(
                        id,
                        MockWeak {
                            refs: 1,
                            alive: true,
                        },
                    );
                    id
                },
                |_| {
                    *queries.borrow_mut() += 1;
                    *current_meta.borrow()
                },
            )
        };

        // 1. Initial lookup queries once and caches while alive.
        assert_eq!(
            lookup(0x1000, true),
            Some(RawMeta {
                vid: 0x045e,
                pid: 0x028e,
                wgi_id: 111,
                hid_inst: 1
            })
        );
        assert_eq!(
            lookup(0x1000, true),
            Some(RawMeta {
                vid: 0x045e,
                pid: 0x028e,
                wgi_id: 111,
                hid_inst: 1
            })
        );
        assert_eq!(*queries.borrow(), 1);
        assert_eq!(weaks.borrow()[&100].refs, 1);

        // 2. Original COM object dies and a new controller (same VID/PID, different wgi_id)
        //    is allocated at the exact same address 0x1000 (ABA reuse).
        weaks.borrow_mut().get_mut(&100).unwrap().alive = false;
        *current_meta.borrow_mut() = Some(RawMeta {
            vid: 0x045e,
            pid: 0x028e,
            wgi_id: 222,
            hid_inst: 2,
        });
        assert_eq!(
            lookup(0x1000, true),
            Some(RawMeta {
                vid: 0x045e,
                pid: 0x028e,
                wgi_id: 222,
                hid_inst: 2
            })
        );
        assert_eq!(*queries.borrow(), 2);
        assert_eq!(
            weaks.borrow()[&100].refs,
            0,
            "stale weak ref must be released"
        );
        assert_eq!(weaks.borrow()[&101].refs, 1);

        // 3. Object without IWeakReferenceSource returns metadata without poisoning the cache.
        assert_eq!(
            lookup(0x2000, false),
            Some(RawMeta {
                vid: 0x045e,
                pid: 0x028e,
                wgi_id: 222,
                hid_inst: 2
            })
        );
        assert_eq!(
            lookup(0x2000, false),
            Some(RawMeta {
                vid: 0x045e,
                pid: 0x028e,
                wgi_id: 222,
                hid_inst: 2
            })
        );
        assert_eq!(*queries.borrow(), 4);

        // 4. Failed query (None) is cached while alive (avoiding repeated 1000Hz COM queries)
        //    and re-queried once the original object dies.
        *current_meta.borrow_mut() = None;
        assert_eq!(lookup(0x3000, true), None);
        assert_eq!(lookup(0x3000, true), None);
        assert_eq!(*queries.borrow(), 5);
        weaks.borrow_mut().get_mut(&102).unwrap().alive = false;
        *current_meta.borrow_mut() = Some(RawMeta {
            vid: 0x054c,
            pid: 0x0ce6,
            wgi_id: 333,
            hid_inst: 3,
        });
        assert_eq!(
            lookup(0x3000, true),
            Some(RawMeta {
                vid: 0x054c,
                pid: 0x0ce6,
                wgi_id: 333,
                hid_inst: 3
            })
        );
        assert_eq!(*queries.borrow(), 6);
        assert_eq!(
            weaks.borrow()[&102].refs,
            0,
            "stale negative-cache weak ref released"
        );

        // 5. Capacity eviction at 32 entries releases the oldest weak ref cleanly.
        for i in 0..34usize {
            assert!(lookup(0x4000 + i * 8, true).is_some());
        }
        assert_eq!(
            weaks.borrow()[&101].refs,
            0,
            "oldest entry evicted and weak ref released"
        );

        // 6. Clearing releases all remaining held weak refs.
        cache.clear(|wr| {
            let mut map = weaks.borrow_mut();
            let w = map.get_mut(&wr).unwrap();
            assert!(w.refs > 0);
            w.refs -= 1;
        });
        assert!(
            weaks.borrow().values().all(|w| w.refs == 0),
            "all weak refs released on clear"
        );
    }
}
