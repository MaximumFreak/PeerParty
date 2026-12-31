//! Which controller a HID handle, a Raw Input device or a device path is, by the key the
//! session host gives a copy's own controller (`input_shm::hid_key`: vendor, product and
//! serial number; or, for a device with no serial of its own or one another device
//! shares, `input_shm::hid_instance_key`: where it's plugged in), and whether it's a game
//! controller at all (a gamepad, joystick or multi-axis collection). A split-screen copy sees one controller: its own, read as it
//! is. The other players' game controllers aren't there for it: opening one fails as
//! if it were unplugged (`refuse_open`, from the file hooks in saves.rs), Raw Input
//! doesn't list them (`input::raw_device_list`) and a handle opened before reads as
//! unplugged (hid.rs).
//!
//! ## Lock Discipline
//! `DeviceState` owns six leaf mutexes (`raw`, `paths`, `standby_anchor`, `opened`,
//! `sides`, `kbm_cache.write`):
//! - Never nest any two `DeviceState` locks, and never hold a `DeviceState` lock across
//!   Win32 device I/O (`CreateFileW`, `GetRawInputDeviceInfoW`, `CM_Get_Device_Interface_ListW`,
//!   `HidD_*`) or calls into `super::hid::reopened`.
//! - Lock-free hot paths: `game_opens_pads` (`Relaxed`), `opened_any` (`Acquire`/`Release`),
//!   `winexinput_handles` (lock-free `[AtomicUsize; 64]` table safe inside `CloseHandle` and
//!   on the `ReadFile`/`DeviceIoControl` hot path), `hid_fns` and `thread_desc_fns`
//!   (`OnceLock`), and `kbm_cache.lookup` (open-addressed seqlock using `epoch` +
//!   `dev`/`key` atomics with zero locks or allocations on hit).
//! - Thread-local re-entrancy guards: `ASKING` (prevents `of_path`'s `CreateFileW` from
//!   re-entering `refuse_open`/`opened`) and `LOOKING` (prevents nested `of_raw` lookups).

mod access;
#[cfg(test)]
mod tests;
mod wine;

pub(super) use access::{
    cached_path_for, forget_devices, game_opens_pads, hid_interface_paths, kbm_key_of_raw,
    may_unplug_for, opened_any, opened_seen, place,
};
use access::{ids_in_path, opened_inst};
pub use access::{opened_a, opened_w, refuse_open_a, refuse_open_w};
#[cfg(test)]
use wine::is_wine_xinput_thread_name;
pub(super) use wine::{
    is_standby_anchor_path, is_standby_handle, is_wine_xinput_thread, is_winexinput_handle,
    is_winexinput_path, is_xinput_path, latch_standby_anchor, needs_carrier_anchor,
    set_standby_anchor, standby_anchor, untrack_winexinput_handle,
};

use peerparty_base::seqlock::SeqLock;
use peerparty_base::sync::traced::Mutex;
use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use peerparty_protocol::input_shm::{InputSnapshot, hid_instance_key, hid_key};

use super::{module, proc_addr};
use crate::log;

/// `HIDD_ATTRIBUTES`.
#[repr(C)]
struct Attributes {
    size: u32,
    vid: u16,
    pid: u16,
    version: u16,
}

type GetAttributes = unsafe extern "system" fn(usize, *mut Attributes) -> u8;
type GetSerial = unsafe extern "system" fn(usize, *mut u16, u32) -> u8;
type GetPreparsed = unsafe extern "system" fn(usize, *mut usize) -> u8;
type FreePreparsed = unsafe extern "system" fn(usize) -> u8;
type GetCaps = unsafe extern "system" fn(usize, *mut [u16; 32]) -> i32;
type GetValueCaps = unsafe extern "system" fn(i32, *mut HidpValueCaps, *mut u16, usize) -> i32;
type SetUsageValue = unsafe extern "system" fn(i32, u16, u16, u16, u32, usize, *mut u8, u32) -> i32;
type GetDeviceInfo = unsafe extern "system" fn(isize, u32, *mut u16, *mut u32) -> u32;

/// `HIDP_VALUE_CAPS` (72 bytes on both x86 and x64).
#[repr(C)]
#[derive(Clone, Copy)]
struct HidpValueCaps {
    usage_page: u16,
    report_id: u8,
    is_alias: u8,
    bit_field: u16,
    link_collection: u16,
    link_usage: u16,
    link_usage_page: u16,
    is_range: u8,
    is_string_range: u8,
    is_designator_range: u8,
    is_absolute: u8,
    has_null: u8,
    reserved: u8,
    bit_size: u16,
    report_count: u16,
    reserved2: [u16; 5],
    units_exp: u32,
    units: u32,
    logical_min: i32,
    logical_max: i32,
    physical_min: i32,
    physical_max: i32,
    usage_min: u16,
    usage_max: u16,
    tail: [u16; 6],
}

impl HidpValueCaps {
    fn zeroed() -> Self {
        // SAFETY: `HidpValueCaps` is a plain-old-data Win32 struct valid when zeroed.
        unsafe { std::mem::zeroed() }
    }
}

const RIDI_DEVICENAME: u32 = 0x2000_0007;
const HIDP_STATUS_SUCCESS: i32 = 0x0011_0000;
const USAGE_PAGE_GENERIC: u16 = 0x01;
const USAGE_PAGE_SIMULATION: u16 = 0x02;

/// A HID device as the hook sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Hid {
    pub vid: u16,
    pub pid: u16,
    /// Its key by its serial number (`input_shm::hid_key`); 0 when it has none.
    pub key: u64,
    /// Its key by where it's plugged in (`input_shm::hid_instance_key`); 0 when its path
    /// isn't known (a handle opened before the hook) and it couldn't be placed.
    pub inst: u64,
    /// A gamepad, joystick or multi-axis controller (its top collection's usage).
    pub controller: bool,
}

impl Hid {
    /// Whether the session's key for a copy's controller (`snap.pad.hid_key`) names it.
    pub fn is(&self, key: u64) -> bool {
        key != 0 && (self.key == key || self.inst == key)
    }

    /// Whether it can be told apart from an identical device: it has a serial number, or
    /// where it's plugged in is known.
    pub fn placed(&self) -> bool {
        self.key != 0 || self.inst != 0
    }
}

/// Whether a HID top-level collection usage is a game controller's: Generic Desktop
/// joystick, gamepad or multi-axis, or Simulation Controls (flight stick, steering wheel,
/// sailing, spaceship).
pub(super) fn is_controller_usage(page: u16, usage: u16) -> bool {
    (page == USAGE_PAGE_GENERIC && matches!(usage, 0x04 | 0x05 | 0x08))
        || (page == USAGE_PAGE_SIMULATION && matches!(usage, 0x01 | 0x02 | 0x04 | 0x05))
}

struct HidFns {
    attributes: GetAttributes,
    serial: GetSerial,
    preparsed: GetPreparsed,
    free: FreePreparsed,
    caps: GetCaps,
    get_value_caps: Option<GetValueCaps>,
    set_usage_value: Option<SetUsageValue>,
}

type GetThreadDescriptionFn =
    unsafe extern "system" fn(*mut std::ffi::c_void, *mut *mut u16) -> i32;
type LocalFreeFn = unsafe extern "system" fn(*mut std::ffi::c_void) -> *mut std::ffi::c_void;

struct ThreadDescFns {
    get_description: GetThreadDescriptionFn,
    local_free: LocalFreeFn,
}

/// Devices already placed, by vendor, product and serial key: where each is plugged in
/// and whether it's an XInput controller's HID side.
type Placed = (u16, u16, u64, Option<(u64, bool)>);

const KBM_CACHE_CAP: usize = 64;

/// Lock-free 64-entry open-addressed cache mapping Win32 `HANDLE` (`hDevice`) to its
/// stable `kbm_device_key` (`u64`) for zero-overhead per-device KB/M filtering on the
/// `WM_INPUT` hot path (zero mutex locks, zero allocations on hit).
struct KbmDeviceCache {
    dev: [AtomicIsize; KBM_CACHE_CAP],
    key: [AtomicU64; KBM_CACHE_CAP],
    write: Mutex<()>,
    epoch: AtomicU32,
}

impl KbmDeviceCache {
    const fn new() -> Self {
        Self {
            dev: [const { AtomicIsize::new(0) }; KBM_CACHE_CAP],
            key: [const { AtomicU64::new(0) }; KBM_CACHE_CAP],
            write: Mutex::new("input.device.kbm_cache_write", ()),
            epoch: AtomicU32::new(0),
        }
    }

    fn lookup(&self, dev: isize, start: usize) -> Option<u64> {
        SeqLock::new(&self.epoch).try_read_once(false, |_| {
            for probe in 0..KBM_CACHE_CAP {
                let idx = (start + probe) & (KBM_CACHE_CAP - 1);
                let (Some(d), Some(key_slot)) = (self.dev.get(idx), self.key.get(idx)) else {
                    break;
                };
                let h = d.load(Ordering::Acquire);
                if h == dev {
                    let k = key_slot.load(Ordering::Acquire);
                    return (k != 0).then_some(k);
                }
                if h == 0 {
                    break;
                }
            }
            None
        })
    }

    fn insert(&self, dev: isize, start: usize, key: u64) {
        let _g = super::lock_state(&self.write, "device::kbm_cache");
        for probe in 0..KBM_CACHE_CAP {
            let idx = (start + probe) & (KBM_CACHE_CAP - 1);
            let (Some(d), Some(key_slot)) = (self.dev.get(idx), self.key.get(idx)) else {
                continue;
            };
            let h = d.load(Ordering::Relaxed);
            if h == dev || h == 0 {
                key_slot.store(key, Ordering::Release);
                d.store(dev, Ordering::Release);
                return;
            }
        }
    }

    fn clear(&self) {
        let _g = super::lock_state(&self.write, "device::kbm_cache");
        SeqLock::new(&self.epoch).write(|| {
            for (d, k) in self.dev.iter().zip(&self.key) {
                d.store(0, Ordering::Release);
                k.store(0, Ordering::Release);
            }
        });
    }
}

const WINEXINPUT_HANDLES_CAP: usize = 64;

/// Lock-free set of handles opened via Wine's private `GUID_DEVINTERFACE_WINEXINPUT`
/// interface or `wine_xinput_hid_update` worker thread (exempt from HID read/write
/// blocking). Strictly lock-free so `CloseHandle` can untrack closed handles without
/// risking deadlock and `hid::judge` never takes a mutex on the I/O hot path.
struct WinexinputHandles {
    slots: [AtomicUsize; WINEXINPUT_HANDLES_CAP],
    next: AtomicUsize,
    any: AtomicBool,
}

impl WinexinputHandles {
    const fn new() -> Self {
        Self {
            slots: [const { AtomicUsize::new(0) }; WINEXINPUT_HANDLES_CAP],
            next: AtomicUsize::new(0),
            any: AtomicBool::new(false),
        }
    }

    fn insert(&self, h: usize) {
        if h == 0 || h == usize::MAX {
            return;
        }
        for slot in &self.slots {
            if slot.load(Ordering::Acquire) == h {
                self.any.store(true, Ordering::Release);
                return;
            }
        }
        for slot in &self.slots {
            if slot
                .compare_exchange(0, h, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                self.any.store(true, Ordering::Release);
                return;
            }
        }
        let victim = self.next.fetch_add(1, Ordering::Relaxed) % WINEXINPUT_HANDLES_CAP;
        if let Some(slot) = self.slots.get(victim) {
            slot.store(h, Ordering::Release);
        }
        self.any.store(true, Ordering::Release);
    }

    fn remove(&self, h: usize) {
        if h == 0 || h == usize::MAX || !self.any.load(Ordering::Acquire) {
            return;
        }
        for slot in &self.slots {
            if slot.load(Ordering::Acquire) == h {
                let _ = slot.compare_exchange(h, 0, Ordering::AcqRel, Ordering::Relaxed);
            }
        }
    }

    fn contains(&self, h: usize) -> bool {
        if h == 0 || h == usize::MAX || !self.any.load(Ordering::Acquire) {
            return false;
        }
        self.slots.iter().any(|s| s.load(Ordering::Acquire) == h)
    }
}

type RawDeviceCache = Mutex<VecDeque<(isize, Option<Hid>, Option<Option<u8>>)>>;
type DevicePathCache = Mutex<VecDeque<(Vec<u16>, Option<Hid>, Option<bool>)>>;

/// Consolidated process-global state for HID/Raw Input device identification, standby
/// carrier anchoring, opened-handle tracking, and the lock-free KB/M handle cache.
struct DeviceState {
    hid_fns: OnceLock<Option<HidFns>>,
    thread_desc_fns: OnceLock<Option<ThreadDescFns>>,
    /// Devices already asked, by Raw Input device handle: `(hDevice, Hid, xinput_ig_index)`.
    raw: RawDeviceCache,
    /// Paths already judged, with what they are and whether the last open was refused.
    paths: DevicePathCache,
    /// Single cloaked `&IG_` XInput HID device exposed while unseated with
    /// `INPUT_FLAG_PAD_STANDBY` or seated with a pure-virtual SHM pad.
    standby_anchor: Mutex<Option<Hid>>,
    /// The game opens HID game controllers itself (any player's, refused or not).
    game_opens_pads: AtomicBool,
    /// HID devices the game opened through `CreateFile`: `(handle, is_xinput_path, inst_key)`.
    opened: Mutex<std::collections::VecDeque<(usize, bool, u64)>>,
    opened_any: AtomicBool,
    /// Handles opened via Wine's private `GUID_DEVINTERFACE_WINEXINPUT` interface or
    /// `wine_xinput_hid_update` worker thread (exempt from HID read/write blocking).
    winexinput_handles: WinexinputHandles,
    /// Pre-hook handles placed against `CM_Get_Device_Interface_ListW`.
    sides: Mutex<VecDeque<Placed>>,
    /// Lock-free Raw Input `hDevice` -> `kbm_device_key` cache.
    kbm_cache: KbmDeviceCache,
}

impl DeviceState {
    const fn new() -> Self {
        Self {
            hid_fns: OnceLock::new(),
            thread_desc_fns: OnceLock::new(),
            raw: Mutex::new("input.device.raw", VecDeque::new()),
            paths: Mutex::new("input.device.paths", VecDeque::new()),
            standby_anchor: Mutex::new("input.device.standby_anchor", None),
            game_opens_pads: AtomicBool::new(false),
            opened: Mutex::new("input.device.opened", std::collections::VecDeque::new()),
            opened_any: AtomicBool::new(false),
            winexinput_handles: WinexinputHandles::new(),
            sides: Mutex::new("input.device.sides", VecDeque::new()),
            kbm_cache: KbmDeviceCache::new(),
        }
    }
}

static STATE: DeviceState = DeviceState::new();

/// hid.dll's calls, from System32 (loaded when the game hasn't: a game reading Raw Input
/// or DirectInput never needs it itself).
fn hid() -> Option<&'static HidFns> {
    if let Some(f) = STATE.hid_fns.get() {
        return f.as_ref();
    }
    let m = module("hid.dll").or_else(|| {
        // Not from a load notification: the loader lock would be held (and the next
        // call tries again).
        if crate::watch::in_loader() {
            return None;
        }
        let wide: Vec<u16> = "hid.dll".encode_utf16().chain(Some(0)).collect();
        use windows_sys::Win32::System::LibraryLoader::{
            LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
        };
        // SAFETY: `wide` is NUL-terminated UTF-16 naming a System32 DLL.
        let m = unsafe {
            LoadLibraryExW(
                wide.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        (!m.is_null()).then_some(m)
    })?;
    super::module_loaded("hid.dll");
    let get = |name: &std::ffi::CStr| proc_addr(m, name.as_ptr().cast());
    STATE
        .hid_fns
        .get_or_init(|| {
            // SAFETY: Each resolved `hid.dll` export matches its declared Win32 signature.
            Some(unsafe {
                HidFns {
                    attributes: std::mem::transmute::<usize, GetAttributes>(get(
                        c"HidD_GetAttributes",
                    )?),
                    serial: std::mem::transmute::<usize, GetSerial>(get(
                        c"HidD_GetSerialNumberString",
                    )?),
                    preparsed: std::mem::transmute::<usize, GetPreparsed>(get(
                        c"HidD_GetPreparsedData",
                    )?),
                    free: std::mem::transmute::<usize, FreePreparsed>(get(
                        c"HidD_FreePreparsedData",
                    )?),
                    caps: std::mem::transmute::<usize, GetCaps>(get(c"HidP_GetCaps")?),
                    get_value_caps: get(c"HidP_GetValueCaps")
                        .map(|a| std::mem::transmute::<usize, GetValueCaps>(a)),
                    set_usage_value: get(c"HidP_SetUsageValue")
                        .map(|a| std::mem::transmute::<usize, SetUsageValue>(a)),
                }
            })
        })
        .as_ref()
}

/// Computes the neutral resting value for a HID Generic Desktop axis (`X..Rz`).
fn rest_axis_value(logical_min: i32, logical_max: i32, bit_size: u16) -> u32 {
    if logical_min < logical_max {
        ((i64::from(logical_min) + i64::from(logical_max) + 1) / 2) as i32 as u32
    } else if logical_min == 0 && (1..=31).contains(&bit_size) {
        1u32 << (bit_size - 1)
    } else {
        0
    }
}

/// Builds a neutral resting HID input report for `h` using its HID preparsed data:
/// all buttons released, hat switch at null/0, and Generic Desktop axes (`X..Rz`)
/// centered at the midpoint of their logical range.
pub(super) fn build_rest_report(h: usize) -> Option<Vec<u8>> {
    let f = hid()?;
    let mut pp = 0usize;
    // SAFETY: `pp` is a valid writable `PHIDP_PREPARSED_DATA` out-parameter.
    if unsafe { (f.preparsed)(h, &mut pp) } == 0 || pp == 0 {
        return None;
    }
    struct FreePp(FreePreparsed, usize);
    impl Drop for FreePp {
        fn drop(&mut self) {
            // SAFETY: `self.1` is a valid preparsed data pointer freed once on drop.
            unsafe { (self.0)(self.1) };
        }
    }
    let _guard = FreePp(f.free, pp);
    let mut caps = [0u16; 32];
    // SAFETY: `caps` is 64 bytes (`HIDP_CAPS`) and `pp` is valid until `_guard` drops.
    if unsafe { (f.caps)(pp, &mut caps) } != HIDP_STATUS_SUCCESS {
        return None;
    }
    let report_len = caps[2] as usize;
    if report_len == 0 || report_len > 1024 {
        return None;
    }
    let mut report = vec![0u8; report_len];
    let val_count_cap = caps[24];
    if let (Some(get_vc), Some(set_uv)) = (f.get_value_caps, f.set_usage_value)
        && val_count_cap > 0
        && val_count_cap <= 128
    {
        let mut count = val_count_cap;
        let mut vcaps = vec![HidpValueCaps::zeroed(); count as usize];
        // SAFETY: `vcaps` has capacity `count` (`HidpValueCaps`, 72 bytes each) and `pp` is valid.
        if unsafe { get_vc(0, vcaps.as_mut_ptr(), &mut count, pp) } == HIDP_STATUS_SUCCESS
            && let Some(slice) = vcaps.get(..count as usize)
            && let Some(first_vc) = slice.first()
        {
            let target_id = slice
                .iter()
                .find(|vc| {
                    vc.usage_page == USAGE_PAGE_GENERIC && vc.has_null == 0 && {
                        let lo = vc.usage_min;
                        let hi = if vc.is_range != 0 && vc.usage_max >= vc.usage_min {
                            vc.usage_max
                        } else {
                            vc.usage_min
                        };
                        lo <= 0x35 && hi >= 0x30
                    }
                })
                .map_or(first_vc.report_id, |vc| vc.report_id);
            if let Some(id_byte) = report.first_mut() {
                *id_byte = target_id;
            }
            for vc in slice {
                if vc.report_id != target_id || vc.has_null != 0 {
                    continue;
                }
                if vc.usage_page != USAGE_PAGE_GENERIC {
                    continue;
                }
                let lo = vc.usage_min;
                let hi = if vc.is_range != 0 && vc.usage_max >= vc.usage_min {
                    vc.usage_max
                } else {
                    vc.usage_min
                };
                let center = rest_axis_value(vc.logical_min, vc.logical_max, vc.bit_size);
                for usage in lo..=hi {
                    if matches!(usage, 0x30..=0x35) {
                        // SAFETY: `report` holds `report_len` writable bytes and `pp` is valid.
                        let _ = unsafe {
                            set_uv(
                                0,
                                vc.usage_page,
                                vc.link_collection,
                                usage,
                                center,
                                pp,
                                report.as_mut_ptr(),
                                report_len as u32,
                            )
                        };
                    }
                }
            }
        }
    }
    Some(report)
}

/// The HID device `h` is open on; None when it isn't one. Where it's plugged in comes
/// from the path the game opened it with, or for a handle opened before the hook from the
/// devices present (`place`).
pub(super) fn of_handle(h: usize) -> Option<Hid> {
    let d = of_handle_at(h, None)?;
    // Only split screen tells devices apart by where they're plugged in.
    let inst = opened_inst(h).unwrap_or_else(|| {
        if super::shm::attached() {
            place(&d).map_or(0, |(inst, _)| inst)
        } else {
            0
        }
    });
    Some(Hid { inst, ..d })
}

/// The HID device `h` is open on, `path` the one it was opened with if known.
fn of_handle_at(h: usize, path: Option<&[u16]>) -> Option<Hid> {
    let f = hid()?;
    let mut a = Attributes {
        size: size_of::<Attributes>() as u32,
        vid: 0,
        pid: 0,
        version: 0,
    };
    // SAFETY: `a` is a valid writable `HIDD_ATTRIBUTES` buffer with `size` initialized.
    if unsafe { (f.attributes)(h, &mut a) } == 0 {
        return None;
    }
    let mut buf = [0u16; 128];
    // SAFETY: `buf` holds `buf.len() * 2` writable bytes for `HidD_GetSerialNumberString`.
    let text = if unsafe { (f.serial)(h, buf.as_mut_ptr(), (buf.len() * 2) as u32) } != 0 {
        let n = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(buf.get(..n).unwrap_or(&buf))
    } else {
        String::new()
    };
    let mut controller = false;
    let mut pp = 0usize;
    // SAFETY: `pp` is a valid writable `PHIDP_PREPARSED_DATA` out-parameter.
    if unsafe { (f.preparsed)(h, &mut pp) } != 0 && pp != 0 {
        // HIDP_CAPS: Usage, UsagePage, then lengths and counts.
        let mut caps = [0u16; 32];
        // SAFETY: `caps` is 64 bytes (`HIDP_CAPS`) and `pp` is valid until `f.free`.
        if unsafe { (f.caps)(pp, &mut caps) } == HIDP_STATUS_SUCCESS {
            controller = is_controller_usage(caps[1], caps[0]);
        }
        // SAFETY: `pp` was returned by `HidD_GetPreparsedData` and is freed once here.
        unsafe { (f.free)(pp) };
    }
    let key = if text.trim().is_empty() {
        0
    } else {
        hid_key(a.vid, a.pid, &text)
    };
    let inst = path
        .and_then(|p| hid_instance_key(a.vid, a.pid, &String::from_utf16_lossy(p)))
        .unwrap_or(0);
    Some(Hid {
        vid: a.vid,
        pid: a.pid,
        key,
        inst,
        controller,
    })
}

thread_local! {
    /// Opening a device to ask what it is (its own CreateFile mustn't be judged).
    static ASKING: Cell<bool> = const { Cell::new(false) };
}

/// Parsed fields of Wine's synthetic Steam Input Raw Input device path:
/// `\\.\pipe\HID#VID_045E&PID_028E&IG_00#<real_VID>&<real_PID>...#<slot>#<pid>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WineSteamPipe {
    vid: u16,
    pid: u16,
    slot: Option<u8>,
    inst: u64,
}

fn is_pipe_prefix(path: &[u16]) -> bool {
    const PIPE_TAIL: &[u8; 5] = b"pipe\\";
    let Some(&[p0, p1, p2, p3, ref tail @ ..]) = path.get(..9) else {
        return false;
    };
    p0 == u16::from(b'\\')
        && p1 == u16::from(b'\\')
        && (p2 == u16::from(b'.') || p2 == u16::from(b'?'))
        && p3 == u16::from(b'\\')
        && tail
            .iter()
            .zip(PIPE_TAIL)
            .all(|(&c, &b)| c < 128 && (c as u8).eq_ignore_ascii_case(&b))
}

fn parse_wine_steam_pipe(path: &[u16]) -> Option<WineSteamPipe> {
    let len = path.iter().position(|c| *c == 0).unwrap_or(path.len());
    let prefix = path.get(..len)?;
    if len < 13 || !is_pipe_prefix(prefix) {
        return None;
    }
    let lower = String::from_utf16_lossy(prefix).to_ascii_lowercase();
    let rest = lower
        .strip_prefix(r"\\.\pipe\")
        .or_else(|| lower.strip_prefix(r"\\?\pipe\"))?;
    let parts: Vec<&str> = rest.split('#').collect();
    let &[p0, p1, real_seg, ..] = parts.as_slice() else {
        return None;
    };
    if p0 != "hid" {
        return None;
    }
    let (vid, pid) = ids_in_path(real_seg)
        .or_else(|| {
            let mut segs = real_seg.split('&');
            let v = segs.next()?;
            let p = segs.next()?;
            if v.len() == 4 && p.len() == 4 {
                Some((
                    u16::from_str_radix(v, 16).ok()?,
                    u16::from_str_radix(p, 16).ok()?,
                ))
            } else {
                None
            }
        })
        .or_else(|| ids_in_path(p1))?;
    let tail = if parts.last().is_some_and(|s| s.starts_with('{')) {
        parts.get(..parts.len().saturating_sub(1)).unwrap_or(&parts)
    } else {
        parts.as_slice()
    };
    let slot = if tail.len() >= 5 {
        let s = tail.get(tail.len() - 2).and_then(|v| v.parse::<u8>().ok());
        let pid_ok = tail.last().is_some_and(|v| v.parse::<u32>().is_ok());
        if pid_ok { s } else { None }
    } else if tail.len() == 4 {
        tail.get(3).and_then(|v| v.parse::<u8>().ok())
    } else {
        None
    };
    let synth = match slot {
        Some(s) => format!(r"\\.\HID#vid_{vid:04x}&pid_{pid:04x}&ig_{s:02x}#{real_seg}&slot_{s}"),
        None => format!(r"\\.\HID#{p1}#{real_seg}"),
    };
    let inst = hid_instance_key(vid, pid, &synth).unwrap_or(0);
    Some(WineSteamPipe {
        vid,
        pid,
        slot,
        inst,
    })
}

fn wine_steam_pipe_hid(path: &[u16]) -> Option<Hid> {
    let p = parse_wine_steam_pipe(path)?;
    Some(Hid {
        vid: p.vid,
        pid: p.pid,
        key: 0,
        inst: p.inst,
        controller: true,
    })
}

/// The HID device at `path` (a device interface path, NUL-terminated); None when it
/// isn't one, or can't be opened to ask.
pub(super) fn of_path(path: &[u16]) -> Option<Hid> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    if path.first().is_none_or(|c| *c == 0) || path.last() != Some(&0) {
        return None;
    }
    // Wine rewrites Steam Input virtual gamepads to synthetic `\\.\pipe\HID#...` names
    // that cannot be opened with `CreateFileW(0)`. Synthesize their `Hid` directly so
    // Raw Input filtering and standby-anchor selection see the real VID/PID and slot.
    if let Some(hid) = wine_steam_pipe_hid(path) {
        return Some(hid);
    }
    // No access asked: enough for the device's attributes and caps, and it never
    // competes with the game's own handle.
    let was = ASKING.with(|a| a.replace(true));
    // SAFETY: `path` is confirmed non-empty and NUL-terminated UTF-16 above.
    let h = unsafe {
        CreateFileW(
            path.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    ASKING.with(|a| a.set(was));
    if h == INVALID_HANDLE_VALUE {
        return None;
    }
    let d = of_handle_at(h as usize, Some(path));
    // SAFETY: `h` is a valid handle returned by `CreateFileW` above.
    unsafe { CloseHandle(h) };
    d
}

thread_local! {
    /// Inside `of_raw` already on this thread: another program's hook of what it calls
    /// (an overlay's, of the HID functions) asked for the device list again.
    static LOOKING: Cell<bool> = const { Cell::new(false) };
}

/// Extracts `&IG_NN` status from a wide HID interface path: `Some(Some(n))` for `&IG_0n`,
/// `Some(None)` for `&IG_` without valid hex digits, `None` when not an `&IG_` path.
/// For Wine's synthetic `\\.\pipe\HID#VID_045E&PID_028E&IG_00#...#<slot>#<pid>` Steam Input
/// paths (where `&IG_00` is hardcoded for every slot), returns the trailing `#<slot>` index.
pub(super) fn xinput_ig_index(path: &[u16]) -> Option<Option<u8>> {
    if is_xinput_path(path)
        && let Some(p) = parse_wine_steam_pipe(path)
    {
        return Some(p.slot);
    }
    for (i, w) in path.windows(4).enumerate() {
        if w.iter()
            .zip(b"&ig_")
            .all(|(a, b)| u8::try_from(*a).is_ok_and(|c| c.to_ascii_lowercase() == *b))
        {
            let digits = path.get(i + 4..i + 6).and_then(|s| {
                let &[d0, d1] = s else { return None };
                let b0 = u8::try_from(d0).ok()?;
                let b1 = u8::try_from(d1).ok()?;
                let text = [b0, b1];
                u8::from_str_radix(std::str::from_utf8(&text).ok()?, 16).ok()
            });
            return Some(digits);
        }
    }
    None
}

/// Records `(path, d)` into `STATE.paths` if not already present so `cached_path_for()`
/// can supply real HID interface paths in `WM_DEVICECHANGE` for Raw Input games too.
pub(super) fn record_path(path: Vec<u16>, d: Option<Hid>) {
    if path.is_empty() {
        return;
    }
    let mut paths = super::lock_state(&STATE.paths, "device::paths");
    if let Some(entry) = paths.iter_mut().find(|(p, _, _)| *p == path) {
        if entry.1.is_none() {
            entry.1 = d;
        }
        return;
    }
    if paths.len() >= 64 {
        paths.pop_front();
    }
    paths.push_back((path, d, None));
}

pub(super) fn of_raw_with_ig(dev: isize) -> (Option<Hid>, Option<Option<u8>>) {
    if let Some(&(_, d, ig)) = super::lock_state(&STATE.raw, "device::raw")
        .iter()
        .find(|(r, _, _)| *r == dev)
    {
        return (d, ig);
    }
    if LOOKING.with(|l| l.replace(true)) {
        return (None, None);
    }
    struct Done;
    impl Drop for Done {
        fn drop(&mut self) {
            LOOKING.with(|l| l.set(false));
        }
    }
    let _done = Done;
    let path = raw_path(dev);
    let ig = path.as_deref().and_then(xinput_ig_index);
    let d = path.as_deref().and_then(of_path);
    if let (Some(p), Some(hid)) = (path, d) {
        record_path(p, Some(hid));
    }
    let mut known = super::lock_state(&STATE.raw, "device::raw");
    if known.len() >= 64 {
        known.pop_front();
    }
    known.push_back((dev, d, ig));
    (d, ig)
}

/// Raw Input device `dev`, a HID one. None when asked again from inside its own lookup
/// (not remembered, so the outer lookup decides).
pub(super) fn of_raw(dev: isize) -> Option<Hid> {
    of_raw_with_ig(dev).0
}

/// Cached Raw Input `hDevice` handle matching `hid_key`, if seen by `of_raw` (prefers
/// the newest entry so a replugged device never returns a stale handle).
pub(super) fn raw_handle_for_hid(key: u64) -> Option<isize> {
    if key == 0 {
        return None;
    }
    super::lock_state(&STATE.raw, "device::raw")
        .iter()
        .rev()
        .find(|(_, d, _)| d.is_some_and(|h| h.is(key)))
        .map(|(h, _, _)| *h)
}

/// Raw Input device `dev`'s interface path, NUL-terminated.
fn raw_path(dev: isize) -> Option<Vec<u16>> {
    let m = module("user32.dll")?;
    // The real one when the game's is hooked (`input::raw_device_info`): that hook asks
    // what the device is, which would ask its path again.
    // SAFETY: `GetRawInputDeviceInfoW` matches the `GetDeviceInfo` signature.
    let export: GetDeviceInfo =
        unsafe { std::mem::transmute(proc_addr(m, c"GetRawInputDeviceInfoW".as_ptr().cast())?) };
    let get = |dev: isize, cmd: u32, buf: *mut u16, len: *mut u32| -> u32 {
        // SAFETY: `buf` and `len` match `GetRawInputDeviceInfoW` preconditions.
        match unsafe { super::call_real_raw_device_info_w(dev, cmd, buf.cast(), len) } {
            Some(ret) => ret,
            // SAFETY: `export` is the resolved `GetRawInputDeviceInfoW` function.
            None => unsafe { export(dev, cmd, buf, len) },
        }
    };
    let mut len = 0u32;
    get(dev, RIDI_DEVICENAME, std::ptr::null_mut(), &mut len);
    if len == 0 || len > 1024 {
        return None;
    }
    let mut buf = vec![0u16; len as usize + 1];
    let got = get(dev, RIDI_DEVICENAME, buf.as_mut_ptr(), &mut len);
    if got == u32::MAX || got == 0 {
        return None;
    }
    buf.truncate(got as usize);
    if buf.last() != Some(&0) {
        buf.push(0);
    }
    Some(buf)
}

/// Whether device `d` is any of this copy's assigned controllers (`0..pad_count`).
pub(super) fn is_own(d: &Hid, snap: &InputSnapshot) -> bool {
    own_hid_key(d, snap) != 0
}

/// The matching `(port, hid_key)` among this copy's connected controllers.
pub(super) fn own_pad_port(d: &Hid, snap: &InputSnapshot) -> Option<(usize, u64)> {
    for i in 0..snap.effective_pad_count() {
        if let Some(p) = snap.pad_at(i)
            && p.connected
            && d.is(p.hid_key)
        {
            return Some((i, p.hid_key));
        }
    }
    None
}

/// The matching `hid_key` among this copy's connected controllers (`0` if `d` isn't one).
pub(super) fn own_hid_key(d: &Hid, snap: &InputSnapshot) -> u64 {
    own_pad_port(d, snap).map_or(0, |(_, key)| key)
}

/// Whether device `d` is a game controller that isn't this copy's: another player's, or
/// any when the copy plays with the keyboard.
pub(super) fn is_others(d: &Hid, snap: &InputSnapshot) -> bool {
    d.controller && !is_own(d, snap)
}

/// Whether `path` names a HID device (`\\?\HID#...`, `\\.\HID#...`, or Wine's
/// synthetic Steam Input `\\.\pipe\HID#...`, any case).
pub(super) fn is_hid_path(path: &[u16]) -> bool {
    const PREFIXES: [&[u8]; 4] = [
        b"\\\\?\\hid#",
        b"\\\\.\\hid#",
        b"\\\\.\\pipe\\hid#",
        b"\\\\?\\pipe\\hid#",
    ];
    PREFIXES.iter().any(|p| {
        path.len() >= p.len()
            && path
                .iter()
                .zip(p.iter())
                .all(|(a, b)| u8::try_from(*a).is_ok_and(|c| c.to_ascii_lowercase() == *b))
    })
}

/// Whether the NUL-terminated path at `name` (wide, or ANSI when `wide` is false) starts
/// as a HID device's (`is_hid_path`), from its first 13 characters: every CreateFile in a
/// split-screen copy asks, and nearly none is one, so nothing is copied for them.
fn hid_prefix(name: *const u8, wide: bool) -> bool {
    let mut head = [0u16; 13];
    let mut len = 0;
    for c in &mut head {
        let v = if wide {
            // SAFETY: Caller passes a valid NUL-terminated UTF-16 string pointer.
            unsafe { *name.cast::<u16>().add(len) }
        } else {
            // SAFETY: Caller passes a valid NUL-terminated ANSI string pointer.
            u16::from(unsafe { *name.add(len) })
        };
        if v == 0 {
            break;
        }
        *c = v;
        len += 1;
    }
    head.get(..len).is_some_and(is_hid_path)
}
