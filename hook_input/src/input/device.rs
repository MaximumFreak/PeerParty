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

use peerparty_base::seqlock::SeqLock;
use peerparty_base::sync::traced::Mutex;
use std::cell::Cell;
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
                let h = self.dev[idx].load(Ordering::Acquire);
                if h == dev {
                    let k = self.key[idx].load(Ordering::Acquire);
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
            let h = self.dev[idx].load(Ordering::Relaxed);
            if h == dev || h == 0 {
                self.key[idx].store(key, Ordering::Release);
                self.dev[idx].store(dev, Ordering::Release);
                return;
            }
        }
    }

    fn clear(&self) {
        let _g = super::lock_state(&self.write, "device::kbm_cache");
        SeqLock::new(&self.epoch).write(|| {
            for i in 0..KBM_CACHE_CAP {
                self.dev[i].store(0, Ordering::Release);
                self.key[i].store(0, Ordering::Release);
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
        self.slots[victim].store(h, Ordering::Release);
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

/// Consolidated process-global state for HID/Raw Input device identification, standby
/// carrier anchoring, opened-handle tracking, and the lock-free KB/M handle cache.
struct DeviceState {
    hid_fns: OnceLock<Option<HidFns>>,
    thread_desc_fns: OnceLock<Option<ThreadDescFns>>,
    /// Devices already asked, by Raw Input device handle: `(hDevice, Hid, xinput_ig_index)`.
    raw: Mutex<Vec<(isize, Option<Hid>, Option<Option<u8>>)>>,
    /// Paths already judged, with what they are and whether the last open was refused.
    paths: Mutex<Vec<(Vec<u16>, Option<Hid>, Option<bool>)>>,
    /// Single cloaked `&IG_` XInput HID device exposed while unseated with
    /// `INPUT_FLAG_PAD_STANDBY` or seated with a pure-virtual SHM pad.
    standby_anchor: Mutex<Option<Hid>>,
    /// The game opens HID game controllers itself (any player's, refused or not).
    game_opens_pads: AtomicBool,
    /// HID devices the game opened through `CreateFile`: `(handle, is_xinput_path, inst_key)`.
    opened: Mutex<Vec<(usize, bool, u64)>>,
    opened_any: AtomicBool,
    /// Handles opened via Wine's private `GUID_DEVINTERFACE_WINEXINPUT` interface or
    /// `wine_xinput_hid_update` worker thread (exempt from HID read/write blocking).
    winexinput_handles: WinexinputHandles,
    /// Pre-hook handles placed against `CM_Get_Device_Interface_ListW`.
    sides: Mutex<Vec<Placed>>,
    /// Lock-free Raw Input `hDevice` -> `kbm_device_key` cache.
    kbm_cache: KbmDeviceCache,
}

impl DeviceState {
    const fn new() -> Self {
        Self {
            hid_fns: OnceLock::new(),
            thread_desc_fns: OnceLock::new(),
            raw: Mutex::new("input.device.raw", Vec::new()),
            paths: Mutex::new("input.device.paths", Vec::new()),
            standby_anchor: Mutex::new("input.device.standby_anchor", None),
            game_opens_pads: AtomicBool::new(false),
            opened: Mutex::new("input.device.opened", Vec::new()),
            opened_any: AtomicBool::new(false),
            winexinput_handles: WinexinputHandles::new(),
            sides: Mutex::new("input.device.sides", Vec::new()),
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
        let m = unsafe {
            LoadLibraryExW(
                wide.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        (!m.is_null()).then_some(m)
    })?;
    super::hid::module_loaded();
    let get = |name: &std::ffi::CStr| proc_addr(m, name.as_ptr().cast());
    STATE
        .hid_fns
        .get_or_init(|| {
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
    if unsafe { (f.preparsed)(h, &mut pp) } == 0 || pp == 0 {
        return None;
    }
    struct FreePp(FreePreparsed, usize);
    impl Drop for FreePp {
        fn drop(&mut self) {
            unsafe { (self.0)(self.1) };
        }
    }
    let _guard = FreePp(f.free, pp);
    let mut caps = [0u16; 32];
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
        if unsafe { get_vc(0, vcaps.as_mut_ptr(), &mut count, pp) } == HIDP_STATUS_SUCCESS
            && count > 0
        {
            let slice = &vcaps[..count as usize];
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
                .map_or(slice[0].report_id, |vc| vc.report_id);
            report[0] = target_id;
            for vc in slice {
                if vc.report_id != report[0] || vc.has_null != 0 {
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
    if unsafe { (f.attributes)(h, &mut a) } == 0 {
        return None;
    }
    let mut buf = [0u16; 128];
    let text = if unsafe { (f.serial)(h, buf.as_mut_ptr(), (buf.len() * 2) as u32) } != 0 {
        let n = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..n])
    } else {
        String::new()
    };
    let mut controller = false;
    let mut pp = 0usize;
    if unsafe { (f.preparsed)(h, &mut pp) } != 0 && pp != 0 {
        // HIDP_CAPS: Usage, UsagePage, then lengths and counts.
        let mut caps = [0u16; 32];
        if unsafe { (f.caps)(pp, &mut caps) } == HIDP_STATUS_SUCCESS {
            controller = is_controller_usage(caps[1], caps[0]);
        }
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

fn parse_wine_steam_pipe(path: &[u16]) -> Option<WineSteamPipe> {
    let len = path.iter().position(|c| *c == 0).unwrap_or(path.len());
    if len < 13 {
        return None;
    }
    let lower = String::from_utf16_lossy(&path[..len]).to_ascii_lowercase();
    let rest = lower
        .strip_prefix(r"\\.\pipe\")
        .or_else(|| lower.strip_prefix(r"\\?\pipe\"))?;
    let parts: Vec<&str> = rest.split('#').collect();
    if parts.len() < 3 || parts[0] != "hid" {
        return None;
    }
    let real_seg = parts[2];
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
        .or_else(|| ids_in_path(parts[1]))?;
    let tail = if parts.last().is_some_and(|s| s.starts_with('{')) {
        &parts[..parts.len() - 1]
    } else {
        &parts[..]
    };
    let slot = if tail.len() >= 5 {
        let s = tail[tail.len() - 2].parse::<u8>().ok();
        let pid_ok = tail[tail.len() - 1].parse::<u32>().is_ok();
        if pid_ok { s } else { None }
    } else if tail.len() == 4 {
        tail[3].parse::<u8>().ok()
    } else {
        None
    };
    let synth = match slot {
        Some(s) => format!(r"\\.\HID#vid_{vid:04x}&pid_{pid:04x}&ig_{s:02x}#{real_seg}&slot_{s}"),
        None => format!(r"\\.\HID#{}#{real_seg}", parts[1]),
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
                let b0 = u8::try_from(s[0]).ok()?;
                let b1 = u8::try_from(s[1]).ok()?;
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
        paths.remove(0);
    }
    paths.push((path, d, None));
}

/// Raw Input device `dev`, a HID one. None when asked again from inside its own lookup
/// (not remembered, so the outer lookup decides).
pub(super) fn of_raw(dev: isize) -> Option<Hid> {
    if let Some(&(_, d, _)) = super::lock_state(&STATE.raw, "device::raw")
        .iter()
        .find(|(r, _, _)| *r == dev)
    {
        return d;
    }
    if LOOKING.with(|l| l.replace(true)) {
        return None;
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
        known.remove(0);
    }
    known.push((dev, d, ig));
    d
}

/// Whether Raw Input device `dev` is an `&IG_` XInput HID interface, returning its
/// optional `&IG_NN` index (`Some(Some(0))` for `&IG_00`).
pub(super) fn raw_ig_index(dev: isize) -> Option<Option<u8>> {
    let _ = of_raw(dev);
    super::lock_state(&STATE.raw, "device::raw")
        .iter()
        .find(|(r, _, _)| *r == dev)
        .and_then(|(_, _, ig)| *ig)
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
    let export: GetDeviceInfo =
        unsafe { std::mem::transmute(proc_addr(m, c"GetRawInputDeviceInfoW".as_ptr().cast())?) };
    let get = |dev: isize, cmd: u32, buf: *mut u16, len: *mut u32| -> u32 {
        match super::real_raw_device_info_w() {
            Some(h) => unsafe { h.call(dev, cmd, buf.cast(), len) },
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
            unsafe { *name.cast::<u16>().add(len) }
        } else {
            u16::from(unsafe { *name.add(len) })
        };
        if v == 0 {
            break;
        }
        *c = v;
        len += 1;
    }
    is_hid_path(&head[..len])
}

/// `GUID_DEVINTERFACE_WINEXINPUT` (`{6c53d5fd-6480-440f-b618-476750c5e1a6}`): Wine's
/// private XInput device interface opened by its `wine_xinput_hid_update` worker thread.
pub(super) fn is_winexinput_path(path: &[u16]) -> bool {
    const GUID: &[u8; 36] = b"6c53d5fd-6480-440f-b618-476750c5e1a6";
    path.windows(GUID.len()).any(|w| {
        w.iter()
            .zip(GUID.iter())
            .all(|(a, b)| u8::try_from(*a).is_ok_and(|c| c.to_ascii_lowercase() == *b))
    })
}

fn is_wine_xinput_thread_name(name: &[u16]) -> bool {
    const TARGET: &[u8] = b"wine_xinput_hid_update";
    let len = name.iter().position(|c| *c == 0).unwrap_or(name.len());
    len == TARGET.len()
        && name[..len]
            .iter()
            .zip(TARGET.iter())
            .all(|(a, b)| u8::try_from(*a).is_ok_and(|c| c.to_ascii_lowercase() == *b))
}

fn thread_desc_fns() -> Option<&'static ThreadDescFns> {
    if let Some(f) = STATE.thread_desc_fns.get() {
        return f.as_ref();
    }
    if crate::watch::in_loader() {
        return None;
    }
    let kb = module("kernelbase.dll");
    let k32 = module("kernel32.dll");
    if kb.is_none() && k32.is_none() {
        return None;
    }
    let resolve = |name: &std::ffi::CStr| {
        kb.and_then(|m| proc_addr(m, name.as_ptr().cast()))
            .or_else(|| k32.and_then(|m| proc_addr(m, name.as_ptr().cast())))
    };
    STATE
        .thread_desc_fns
        .get_or_init(|| {
            let get_description = resolve(c"GetThreadDescription")?;
            let local_free = resolve(c"LocalFree")?;
            Some(unsafe {
                ThreadDescFns {
                    get_description: std::mem::transmute::<usize, GetThreadDescriptionFn>(
                        get_description,
                    ),
                    local_free: std::mem::transmute::<usize, LocalFreeFn>(local_free),
                }
            })
        })
        .as_ref()
}

thread_local! {
    /// Cached per-thread check for Wine's `wine_xinput_hid_update` worker thread
    /// (`0` = unknown, `1` = no, `2` = yes).
    static WINE_XINPUT_THREAD: Cell<u8> = const { Cell::new(0) };
}

/// Whether the calling thread is Wine's `xinput1_3`/`xinput1_4`/`xinput9_1_0` background
/// HID worker (`wine_xinput_hid_update`), which opens and reads `GUID_DEVINTERFACE_WINEXINPUT`
/// handles asynchronously outside PeerParty's `IN_XINPUT` scope.
pub(super) fn is_wine_xinput_thread() -> bool {
    if !crate::sys::wine::is_wine() {
        return false;
    }
    match WINE_XINPUT_THREAD.with(Cell::get) {
        1 => return false,
        2 => return true,
        _ => {}
    }
    let Some(fns) = thread_desc_fns() else {
        return false;
    };
    let _err = crate::sys::win::LastErrorGuard::new();
    let mut desc: *mut u16 = std::ptr::null_mut();
    let hr = unsafe {
        (fns.get_description)(
            windows_sys::Win32::System::Threading::GetCurrentThread(),
            &mut desc,
        )
    };
    let (matched, cacheable) = if hr >= 0 && !desc.is_null() {
        let mut buf = [0u16; 64];
        let mut n = 0;
        while n < buf.len() {
            let c = unsafe { *desc.add(n) };
            if c == 0 {
                break;
            }
            buf[n] = c;
            n += 1;
        }
        unsafe { (fns.local_free)(desc.cast()) };
        (is_wine_xinput_thread_name(&buf[..n]), true)
    } else {
        if !desc.is_null() {
            unsafe { (fns.local_free)(desc.cast()) };
        }
        (false, false)
    };
    if cacheable {
        WINE_XINPUT_THREAD.with(|c| c.set(if matched { 2 } else { 1 }));
    }
    matched
}

/// Whether handle `h` was opened by Wine's XInput backend (`GUID_DEVINTERFACE_WINEXINPUT`
/// or `wine_xinput_hid_update`) and must stay exempt from HID blocking.
pub(super) fn is_winexinput_handle(h: usize) -> bool {
    STATE.winexinput_handles.contains(h)
}

/// Removes closed handle `h` from the lock-free `winexinput_handles` table (called from
/// `CloseHandle` before the OS releases `h`, so a reused handle value is never left exempt).
pub(super) fn untrack_winexinput_handle(h: usize) {
    STATE.winexinput_handles.remove(h);
}

/// Whether `path` is an XInput controller's HID side (`&IG_` in it): XInput's own
/// routing and Windows.Gaming.Input's decide what a copy sees of those, and Windows'
/// gamepad stack may open it for the game, so it's never refused.
pub(super) fn is_xinput_path(path: &[u16]) -> bool {
    path.windows(4).any(|w| {
        w.iter()
            .zip(b"&ig_")
            .all(|(a, b)| u8::try_from(*a).is_ok_and(|c| c.to_ascii_lowercase() == *b))
    })
}

fn matches_anchor(d: &Hid, anchor: &Hid) -> bool {
    (anchor.inst != 0 && d.inst == anchor.inst) || (anchor.key != 0 && d.key == anchor.key)
}

/// Sets or clears the active cloaked `&IG_` standby anchor (`None` when leaving Standby).
pub(super) fn set_standby_anchor(anchor: Option<Hid>) {
    *super::lock_state(&STATE.standby_anchor, "device::standby_anchor") = anchor;
}

/// Latches `anchor` as the cloaked `&IG_` standby anchor only if none is latched yet,
/// preventing `raw_device_list()` from clobbering an `&IG_` handle already opened by
/// `CreateFileW` while in Standby. Returns the active anchor.
pub(super) fn latch_standby_anchor(anchor: Hid) -> Hid {
    let mut guard = super::lock_state(&STATE.standby_anchor, "device::standby_anchor");
    *guard.get_or_insert(anchor)
}

/// Returns the currently latched cloaked `&IG_` standby anchor, if any.
pub(super) fn standby_anchor() -> Option<Hid> {
    *super::lock_state(&STATE.standby_anchor, "device::standby_anchor")
}

/// Whether this copy's connected controller(s) have no matched Windows HID key (`hid_key == 0`,
/// e.g. Linux evdev under Proton/Wine, WGI overflow, or an XInput wireless receiver before
/// live-input correlation matches its `&IG_` HID) and therefore need a single cloaked carrier
/// anchor in Raw Input, HID, and DirectInput so engines discover and poll XInput/DirectInput
/// without losing their joystick handle.
pub(super) fn needs_virtual_carrier(snap: &InputSnapshot) -> bool {
    snap.any_pad_connected()
        && (0..snap.effective_pad_count()).all(|i| {
            snap.pad_at(i)
                .is_none_or(|p| !p.connected || p.hid_key == 0)
        })
}

/// Whether this copy should expose a single cloaked `&IG_` carrier anchor (either unseated
/// in Standby with `INPUT_FLAG_PAD_STANDBY`, or seated with a pure-virtual SHM pad).
pub(super) fn needs_carrier_anchor(snap: &InputSnapshot) -> bool {
    (!snap.any_pad_connected() && snap.is_pad_standby()) || needs_virtual_carrier(snap)
}

/// Whether `path` (device `d`) is the single cloaked `&IG_` carrier anchor that may be
/// opened while unseated with `INPUT_FLAG_PAD_STANDBY` or seated with a pure-virtual pad.
pub(super) fn is_standby_anchor_path(path: &[u16], d: &Hid, snap: &InputSnapshot) -> bool {
    if !needs_carrier_anchor(snap) || !d.controller {
        return false;
    }
    if !is_xinput_path(path) && !crate::sys::wine::is_wine() {
        return false;
    }
    let mut guard = super::lock_state(&STATE.standby_anchor, "device::standby_anchor");
    if let Some(anchor) = *guard {
        matches_anchor(d, &anchor)
    } else if d.placed() {
        *guard = Some(*d);
        true
    } else {
        false
    }
}

/// Whether open HID handle `h` (device `d`) is the cloaked carrier anchor that should read
/// at rest (and block output writes) rather than unplugging while in Standby or pure-virtual mode.
pub(super) fn is_standby_handle(h: usize, d: &Hid, snap: &InputSnapshot) -> bool {
    if !needs_carrier_anchor(snap) || !d.controller {
        return false;
    }
    let is_ig = match opened_seen(h) {
        Some(true) => true,
        Some(false) => false,
        None => place(d).is_some_and(|(_, xinput)| xinput),
    };
    if !is_ig && !crate::sys::wine::is_wine() {
        return false;
    }
    let mut guard = super::lock_state(&STATE.standby_anchor, "device::standby_anchor");
    if let Some(anchor) = *guard {
        matches_anchor(d, &anchor)
    } else if d.placed() {
        *guard = Some(*d);
        true
    } else {
        false
    }
}

/// Whether the game's open of `path` (NUL-terminated or not) fails: in a split-screen
/// copy, another player's game controller isn't there for it. Called from every
/// CreateFile; a path that isn't a HID device's costs a comparison.
pub(crate) fn refuse_open(path: &[u16]) -> bool {
    if !super::shm::attached()
        || !is_hid_path(path)
        || super::in_xinput()
        || is_winexinput_path(path)
        || is_wine_xinput_thread()
        || ASKING.with(Cell::get)
    {
        return false;
    }
    // While the overlay has the controllers too (`topology`): opened then, another
    // player's controller became the game's, and was gone when the overlay closed.
    let super::Policy::Virtual(snap) = super::topology() else {
        return false;
    };
    // Never exempt uncorrelated `&IG_` paths (`hid_key == 0`): XInput's own DLL opens
    // already pass through via `super::in_xinput()` above, while a game opening `&IG_`
    // directly (HIDAPI / Raw Input) when `hid_key == 0` would otherwise see every
    // connected XInput controller in every split-screen copy.
    let mut path: Vec<u16> = path.iter().copied().take_while(|c| *c != 0).collect();
    path.push(0);
    let known = super::lock_state(&STATE.paths, "device::paths")
        .iter()
        .find(|(p, _, _)| *p == path)
        .map(|(_, d, r)| (*d, *r));
    let (d, prev_refused) = match known {
        Some((d, r)) => (d, r),
        None => {
            let d = of_path(&path);
            let mut paths = super::lock_state(&STATE.paths, "device::paths");
            if paths.len() >= 64 {
                paths.remove(0);
            }
            paths.push((path.clone(), d, None));
            (d, None)
        }
    };
    let Some(d) = d else { return false };
    if d.controller {
        STATE.game_opens_pads.store(true, Ordering::Relaxed);
    }
    let standby_anchor =
        is_others(&d, &snap) && d.placed() && is_standby_anchor_path(&path, &d, &snap);
    let refuse = is_others(&d, &snap) && d.placed() && !standby_anchor;
    if d.controller && prev_refused != Some(refuse) {
        if let Some(entry) = super::lock_state(&STATE.paths, "device::paths")
            .iter_mut()
            .find(|(p, _, _)| *p == path)
        {
            entry.2 = Some(refuse);
        }
        let what = if refuse {
            "another player's controller: not there for this copy"
        } else if standby_anchor {
            "cloaked &IG_ standby anchor: as it is (reads at rest until a controller claims this seat)"
        } else {
            "this copy's own controller: as it is"
        };
        log!(
            "input: the game opens HID {:04x}:{:04x}, {what}",
            d.vid,
            d.pid
        );
    }
    refuse
}

/// The game opens HID game controllers itself (any player's, refused or not): one may
/// be about to read its own DualSense natively, rather than XInput's (`super::route`).
pub(super) fn game_opens_pads() -> bool {
    STATE.game_opens_pads.load(Ordering::Relaxed)
}

pub(super) fn opened_any() -> bool {
    STATE.opened_any.load(Ordering::Acquire)
}

/// The game opened `path` as handle `h` (CreateFile's result). Leaves the thread's
/// last error as CreateFile set it.
fn opened(path: &[u16], h: isize) {
    // The hook's own opens, to ask a device what it is (`of_path`), aren't the game's.
    if h == -1 || h == 0 || !is_hid_path(path) || ASKING.with(Cell::get) {
        return;
    }
    let _keep = crate::sys::win::LastErrorGuard::new();
    if is_winexinput_path(path) || is_wine_xinput_thread() {
        STATE.winexinput_handles.insert(h as usize);
        if STATE.opened_any.load(Ordering::Acquire) {
            let mut hs = super::lock_state(&STATE.opened, "device::opened");
            hs.retain(|(k, _, _)| *k != h as usize);
            STATE.opened_any.store(!hs.is_empty(), Ordering::Release);
        }
        super::hid::reopened(h as usize);
        return;
    }
    STATE.winexinput_handles.remove(h as usize);
    let xinput = is_xinput_path(path);
    // The vendor and product ids are in the path, the same as the device's own
    // (`input_shm::hid_instance_key` takes them with where it's plugged in).
    let inst = wine_steam_pipe_hid(path)
        .map(|d| d.inst)
        .or_else(|| {
            let text = String::from_utf16_lossy(path);
            ids_in_path(&text).and_then(|(vid, pid)| hid_instance_key(vid, pid, &text))
        })
        .unwrap_or(0);
    let mut hs = super::lock_state(&STATE.opened, "device::opened");
    hs.retain(|(k, _, _)| *k != h as usize);
    if hs.len() >= 64 {
        hs.remove(0);
    }
    hs.push((h as usize, xinput, inst));
    STATE.opened_any.store(true, Ordering::Release);
    drop(hs);
    super::hid::reopened(h as usize);
}

/// Whether the hook saw handle `h` opened (`Some`), and as an XInput controller's HID
/// side (`Some(true)`).
pub(super) fn opened_seen(h: usize) -> Option<bool> {
    super::lock_state(&STATE.opened, "device::opened")
        .iter()
        .find(|(k, _, _)| *k == h)
        .map(|(_, x, _)| *x)
}

/// The key by where it's plugged in of the device the game opened as handle `h`, when the
/// hook saw the path (and it was a HID one).
fn opened_inst(h: usize) -> Option<u64> {
    super::lock_state(&STATE.opened, "device::opened")
        .iter()
        .find(|(k, _, i)| *k == h && *i != 0)
        .map(|(_, _, i)| *i)
}

/// The vendor and product ids in a HID path (`VID_054C&PID_0CE6`, Bluetooth Classic's
/// `VID&0002054C_PID&0CE6`, or Bluetooth LE's `VID&02045E_PID&0B13`).
fn ids_in_path(path: &str) -> Option<(u16, u16)> {
    let lower = path.to_ascii_lowercase();
    let hex = |after: &str| -> Option<u16> {
        let at = lower.find(after)? + after.len();
        let rest = &lower[at..];
        let len = rest.bytes().take_while(u8::is_ascii_hexdigit).count();
        let start = len.checked_sub(4)?;
        u16::from_str_radix(&rest[start..len], 16).ok()
    };
    let vid = hex("vid_").or_else(|| hex("vid&"))?;
    let pid = hex("pid_").or_else(|| hex("pid&"))?;
    Some((vid, pid))
}

/// Whether handle `h` (device `d`) may be unplugged for this copy under `snap`:
/// - Never while inside our own forwarded XInput call (`super::in_xinput()`).
/// - Always when this copy has no controller connected (`!snap.pad.connected`), even if
///   opened pre-hook among identical devices: no controller belongs to an empty seat.
/// - For `&IG_` handles, always unplugged when not `is_own(&d, &snap)` (even while
///   `hid_key == 0` or if opened pre-hook among identical `&IG_` pads): XInput's own DLL
///   reads still go through `super::in_xinput()`, so unplugging direct HID prevents
///   multiple XInput pads from leaking into every split-screen copy.
pub(super) fn may_unplug_for(h: usize, d: &Hid, snap: &InputSnapshot) -> bool {
    if super::in_xinput() || is_wine_xinput_thread() || is_winexinput_handle(h) {
        return false;
    }
    if !snap.any_pad_connected() {
        return true;
    }
    match opened_seen(h) {
        Some(true) => true,
        Some(false) => d.placed(),
        None => place(d).is_some_and(|(inst, xinput)| xinput || d.key != 0 || inst != 0),
    }
}

/// Which of the HID devices present device `d` (opened before the hook could see its
/// path) is: the one with its vendor, product and serial number (or none). Its key by
/// where it's plugged in, and whether it's an XInput controller's HID side (`&IG_` in its
/// path). None when no device present matches, or more than one does (two identical pads
/// without serial numbers: which is which can't be told).
pub(super) fn place(d: &Hid) -> Option<(u64, bool)> {
    if let Some(&(_, _, _, s)) = super::lock_state(&STATE.sides, "device::sides")
        .iter()
        .find(|(v, p, k, _)| (*v, *p, *k) == (d.vid, d.pid, d.key))
    {
        return s;
    }
    let paths = hid_interface_paths();
    if paths.is_empty() {
        // Not there to ask (under the loader lock): asked again next time.
        return None;
    }
    let matching: Vec<(&Vec<u16>, Hid)> = paths
        .iter()
        .filter_map(|p| {
            of_path(p)
                .filter(|o| (o.vid, o.pid, o.key) == (d.vid, d.pid, d.key))
                .map(|o| (p, o))
        })
        .collect();
    // A device's collections are one device: one place.
    let mut places: Vec<u64> = matching.iter().map(|(_, o)| o.inst).collect();
    places.sort_unstable();
    places.dedup();
    let all_xinput = !matching.is_empty() && matching.iter().all(|(p, _)| is_xinput_path(p));
    let side = match places.as_slice() {
        [inst] if *inst != 0 => Some((*inst, matching.iter().any(|(p, _)| is_xinput_path(p)))),
        _ if all_xinput => Some((0, true)),
        _ => None,
    };
    let shown: Vec<String> = matching
        .iter()
        .map(|(p, _)| String::from_utf16_lossy(&p[..p.len().saturating_sub(1)]))
        .collect();
    let what = match (side, places.len()) {
        (None, 0) => format!(
            "no HID device present matches it ({} looked at): left as it is",
            paths.len()
        ),
        (None, 1) => format!(
            "its path can't be placed ({}): left as it is",
            shown.join(", ")
        ),
        (None, n) => format!(
            "{n} identical devices match it ({}): which is which can't be told, left as it is",
            shown.join(", ")
        ),
        (Some((_, true)), _) => format!(
            "an XInput controller's HID side ({}): left to XInput's own routing",
            shown.join(", ")
        ),
        (Some((_, false)), _) => format!(
            "not an XInput controller's ({}): judged as if its opening had been seen",
            shown.join(", ")
        ),
    };
    log!(
        "input: HID {:04x}:{:04x} was opened before the hook could see its path; {what}",
        d.vid,
        d.pid
    );
    let mut s = super::lock_state(&STATE.sides, "device::sides");
    if s.len() >= 64 {
        s.remove(0);
    }
    s.push((d.vid, d.pid, d.key, side));
    side
}

/// Cached HID interface path (NUL-terminated) for `key`, if the game has already touched
/// that device; pure in-memory lookup with no device I/O.
pub(super) fn cached_path_for(key: u64) -> Option<Vec<u16>> {
    if key == 0 {
        return None;
    }
    super::lock_state(&STATE.paths, "device::paths")
        .iter()
        .find(|(_, d, _)| d.is_some_and(|h| h.is(key)))
        .map(|(p, _, _)| p.clone())
}

/// Stable `kbm_device_key` for Raw Input keyboard/mouse handle `dev`.
/// Lock-free lookup on hit; miss calls `GetRawInputDeviceInfoW(RIDI_DEVICENAME)` once.
pub(super) fn kbm_key_of_raw(dev: isize) -> u64 {
    if dev == 0 {
        return 0;
    }
    let start = ((dev as usize).wrapping_mul(0x9E37_79B9) >> 4) & (KBM_CACHE_CAP - 1);
    if let Some(k) = STATE.kbm_cache.lookup(dev, start) {
        return k;
    }
    let key = raw_path(dev)
        .map(|w| {
            let n = w.iter().position(|&c| c == 0).unwrap_or(w.len());
            peerparty_protocol::input_shm::kbm_device_key(&String::from_utf16_lossy(&w[..n]))
        })
        .unwrap_or(0);
    let key = if key != 0 { key } else { dev as usize as u64 };
    STATE.kbm_cache.insert(dev, start, key);
    key
}

/// Controllers came or went (`HostMsg::DevicesChanged`): what was learnt of devices by
/// Raw Input handle or path may be stale (a handle reused, a device in another port).
pub(super) fn forget_devices() {
    super::lock_state(&STATE.raw, "device::raw").clear();
    super::lock_state(&STATE.paths, "device::paths").clear();
    super::lock_state(&STATE.sides, "device::sides").clear();
    STATE.kbm_cache.clear();
}

/// The interface paths (NUL-terminated) of the HID devices present, from cfgmgr32.dll
/// (System32): not through the hooked Raw Input device list.
pub(super) fn hid_interface_paths() -> Vec<Vec<u16>> {
    use windows_sys::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
    // GUID_DEVINTERFACE_HID {4D1E55B2-F16F-11CF-88CB-001111000030}.
    const HID: [u8; 16] = super::guid(
        0x4D1E55B2,
        0xF16F,
        0x11CF,
        [0x88, 0xCB, 0x00, 0x11, 0x11, 0x00, 0x00, 0x30],
    );
    type Size = unsafe extern "system" fn(*mut u32, *const [u8; 16], *const u16, u32) -> u32;
    type List = unsafe extern "system" fn(*const [u8; 16], *const u16, *mut u16, u32, u32) -> u32;
    if crate::watch::in_loader() {
        return Vec::new();
    }
    let m = module("cfgmgr32.dll").or_else(|| {
        let wide: Vec<u16> = "cfgmgr32.dll".encode_utf16().chain(Some(0)).collect();
        let m = unsafe {
            LoadLibraryExW(
                wide.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        (!m.is_null()).then_some(m)
    });
    let Some(m) = m else { return Vec::new() };
    let (Some(size), Some(list)) = (
        proc_addr(m, c"CM_Get_Device_Interface_List_SizeW".as_ptr().cast()),
        proc_addr(m, c"CM_Get_Device_Interface_ListW".as_ptr().cast()),
    ) else {
        return Vec::new();
    };
    let (size, list): (Size, List) =
        unsafe { (std::mem::transmute(size), std::mem::transmute(list)) };
    // A device may arrive between the two calls: tried a few times.
    for _ in 0..3 {
        let mut len = 0u32;
        // CM_GET_DEVICE_INTERFACE_LIST_PRESENT (0); CR_SUCCESS (0), CR_BUFFER_SMALL (0x1a).
        if unsafe { size(&mut len, &HID, std::ptr::null(), 0) } != 0 || len == 0 || len > 1 << 20 {
            return Vec::new();
        }
        let mut buf = vec![0u16; len as usize];
        match unsafe { list(&HID, std::ptr::null(), buf.as_mut_ptr(), len, 0) } {
            0 => {
                return buf
                    .split(|c| *c == 0)
                    .filter(|p| !p.is_empty())
                    .map(|p| p.iter().copied().chain(Some(0)).collect())
                    .collect();
            }
            0x1a => continue,
            _ => return Vec::new(),
        }
    }
    Vec::new()
}

/// A wide path's first characters, up to 1024 (NUL not included).
fn wide_path(name: *const u16) -> Vec<u16> {
    let mut path = Vec::with_capacity(128);
    for i in 0..1024 {
        let c = unsafe { *name.add(i) };
        if c == 0 {
            break;
        }
        path.push(c);
    }
    path
}

/// # Safety
/// CreateFileW (or CreateFile2) of `name` returned `h`; non-null `name` must be NUL-terminated UTF-16.
pub unsafe fn opened_w(name: *const u16, h: isize) {
    if !name.is_null()
        && super::shm::attached()
        && h != -1
        && h != 0
        && hid_prefix(name.cast(), true)
    {
        opened(&wide_path(name), h);
    }
}

/// # Safety
/// CreateFileA of `name` returned `h`; non-null `name` must be NUL-terminated ANSI.
pub unsafe fn opened_a(name: *const u8, h: isize) {
    if name.is_null() || !super::shm::attached() || h == -1 || h == 0 || !hid_prefix(name, false) {
        return;
    }
    let mut path = Vec::with_capacity(128);
    for i in 0..1024 {
        let c = unsafe { *name.add(i) };
        if c == 0 {
            break;
        }
        path.push(u16::from(c));
    }
    opened(&path, h);
}

/// # Safety
/// `refuse_open` for a UTF-16 path; non-null `name` must be NUL-terminated UTF-16.
pub unsafe fn refuse_open_w(name: *const u16) -> bool {
    if name.is_null() || !super::shm::attached() || !hid_prefix(name.cast(), true) {
        return false;
    }
    let mut path = Vec::with_capacity(128);
    for i in 0..1024 {
        let c = unsafe { *name.add(i) };
        if c == 0 {
            break;
        }
        path.push(c);
    }
    refuse_open(&path)
}

/// # Safety
/// `refuse_open` for an ANSI path; non-null `name` must be NUL-terminated ANSI.
pub unsafe fn refuse_open_a(name: *const u8) -> bool {
    if name.is_null() || !super::shm::attached() || !hid_prefix(name, false) {
        return false;
    }
    let mut path = Vec::with_capacity(128);
    for i in 0..1024 {
        let c = unsafe { *name.add(i) };
        if c == 0 {
            break;
        }
        path.push(u16::from(c));
    }
    refuse_open(&path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use peerparty_protocol::input_shm::{InputMode, VirtualPad};

    #[test]
    fn device_paths_are_told_without_copying() {
        let w = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
        let hid = w(r"\\?\HID#VID_054C&PID_0CE6#7&1&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}");
        let pad = w(r"\\.\hid#vid_045e&pid_028e&IG_00#8&2&0#{4d1e55b2}");
        for (p, is_hid, is_pad) in [
            (&hid, true, false),
            (&pad, true, true),
            (&w(r"C:\Games\x\data.pak"), false, false),
            (&w(r"\\?\hi"), false, false),
        ] {
            assert_eq!(hid_prefix(p.as_ptr().cast(), true), is_hid, "{p:?}");
            assert_eq!(is_hid_path(p), is_hid);
            assert_eq!(is_xinput_path(p), is_pad);
        }
        assert!(hid_prefix(c"\\\\.\\HID#x".as_ptr().cast(), false));
        assert!(!hid_prefix(c"\\\\.\\".as_ptr().cast(), false));
    }

    #[test]
    fn only_the_copys_own_device_is_its_own() {
        let snap = |connected, hid_key| InputSnapshot {
            mode: InputMode::Virtual,
            pad: VirtualPad {
                connected,
                hid_key,
                ..Default::default()
            },
            ..Default::default()
        };
        let pad = |key| Hid {
            vid: 1,
            pid: 2,
            key,
            inst: 0,
            controller: true,
        };
        assert!(is_own(&pad(7), &snap(true, 7)));
        assert!(!is_own(&pad(8), &snap(true, 7)), "another player's");
        assert!(!is_own(&pad(0), &snap(true, 0)), "no key is nobody's");
        assert!(!is_own(&pad(7), &snap(false, 7)), "its controller is gone");
        // Without a serial number: by where it's plugged in.
        let unnamed = |inst| Hid {
            vid: 1,
            pid: 2,
            key: 0,
            inst,
            controller: true,
        };
        assert!(is_own(&unnamed(0x55), &snap(true, 0x55)));
        assert!(
            !is_own(&unnamed(0x56), &snap(true, 0x55)),
            "an identical pad in another port"
        );
        assert!(!unnamed(0).placed() && unnamed(0x55).placed() && pad(7).placed());
        assert_eq!(of_path(&[0]), None);
        assert_eq!(
            of_path(
                &"\\\\?\\nothing-here"
                    .encode_utf16()
                    .chain(Some(0))
                    .collect::<Vec<_>>()
            ),
            None
        );
        assert_eq!(of_raw(0x7777_0000), None, "no such Raw Input device");
        assert!(is_others(&pad(8), &snap(true, 7)));
        assert!(!is_others(&pad(7), &snap(true, 7)));
        assert!(
            is_others(&pad(7), &snap(false, 0)),
            "a keyboard player's copy has no controller"
        );
        assert!(
            !is_others(
                &Hid {
                    controller: false,
                    ..pad(8)
                },
                &snap(true, 7)
            ),
            "not a controller: left alone"
        );
        // An empty seat (`!connected`) always allows unplugging even an unplaceable handle.
        assert!(may_unplug_for(0xdead, &unnamed(0), &snap(false, 0)));
    }

    #[test]
    fn vendor_and_product_come_from_a_path() {
        assert_eq!(
            ids_in_path("\\\\?\\HID#VID_054C&PID_0CE6&MI_03#8&1&0&0000#{4d1e55b2}"),
            Some((0x054c, 0x0ce6))
        );
        assert_eq!(
            ids_in_path(
                "\\\\?\\HID#{00001124-0000-1000-8000-00805f9b34fb}_VID&0002054c_PID&0ce6#9&2&0&0000#{4d1e55b2}"
            ),
            Some((0x054c, 0x0ce6))
        );
        assert_eq!(
            ids_in_path(
                "\\\\?\\HID#{00001812-0000-1000-8000-00805f9b34fb}_Dev_VID&02045e_PID&0b13&REV&0509#9&2&0&0000#{4d1e55b2}"
            ),
            Some((0x045e, 0x0b13))
        );
        assert_eq!(
            ids_in_path("\\\\?\\HID#VID_054&PID_0CE6#8&1&0&0000#{4d1e55b2}"),
            None
        );
        assert_eq!(ids_in_path("\\\\?\\HID#Nothing"), None);
    }

    #[test]
    fn hid_paths_are_told_apart() {
        let w = |s: &str| s.encode_utf16().collect::<Vec<_>>();
        assert!(is_hid_path(&w(
            "\\\\?\\HID#VID_054C&PID_0DF2#7&1&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}"
        )));
        assert!(is_hid_path(&w(
            "\\\\?\\hid#{00001124-0000-1000-8000-00805f9b34fb}_vid&0002054c"
        )));
        assert!(!is_hid_path(&w("C:\\Games\\save.dat")));
        assert!(!is_hid_path(&w("\\\\?\\USB#VID_045E&PID_028E")));
        assert!(!is_hid_path(&w("\\\\?\\hi")));
        assert!(is_xinput_path(&w(
            "\\\\?\\HID#VID_045E&PID_028E&IG_00#4&fb85800&0&0000#{4d1e55b2}"
        )));
        assert!(!is_xinput_path(&w(
            "\\\\?\\HID#VID_054C&PID_0DF2#7&1&0000#{4d1e55b2}"
        )));
        assert!(
            is_controller_usage(1, 5) && is_controller_usage(1, 4) && is_controller_usage(1, 8)
        );
        assert!(
            is_controller_usage(2, 1) && is_controller_usage(2, 2),
            "flight stick and racing wheel"
        );
        assert!(!is_controller_usage(1, 6), "a keyboard");
        assert!(!is_controller_usage(0x0c, 5), "consumer controls");
        assert_eq!(
            xinput_ig_index(&w(
                "\\\\?\\HID#VID_045E&PID_028E&IG_00#4&fb85800&0&0000#{4d1e55b2}"
            )),
            Some(Some(0))
        );
        assert_eq!(
            xinput_ig_index(&w(
                "\\\\?\\HID#VID_045E&PID_028E&IG_02#4&fb85800&0&0000#{4d1e55b2}"
            )),
            Some(Some(2))
        );
        assert_eq!(
            xinput_ig_index(&w("\\\\?\\HID#VID_054C&PID_0DF2#7&1&0000#{4d1e55b2}")),
            None
        );
    }

    #[test]
    fn record_path_populates_cached_path_for() {
        let p: Vec<u16> = "\\\\?\\HID#VID_045E&PID_028E&IG_00#test_raw_cache#{4d1e55b2}\0"
            .encode_utf16()
            .collect();
        let h = Hid {
            vid: 0x045e,
            pid: 0x028e,
            key: 0,
            inst: 0x9988_7766,
            controller: true,
        };
        record_path(p.clone(), Some(h));
        assert_eq!(cached_path_for(0x9988_7766), Some(p));
    }

    #[test]
    fn standby_anchor_allows_single_ig_pad_only_when_unseated_with_standby() {
        use peerparty_protocol::input_shm::INPUT_FLAG_PAD_STANDBY;
        assert_eq!(size_of::<HidpValueCaps>(), 72);
        assert_eq!(rest_axis_value(0, 65535, 16), 0x8000);
        assert_eq!(rest_axis_value(-32768, 32767, 16), 0);
        assert_eq!(rest_axis_value(0, 255, 8), 0x80);
        assert_eq!(rest_axis_value(0, -1, 16), 0x8000);

        let ig0: Vec<u16> = "\\\\?\\HID#VID_045E&PID_028E&IG_00#inst0#{4d1e55b2}\0"
            .encode_utf16()
            .collect();
        let ig1: Vec<u16> = "\\\\?\\HID#VID_045E&PID_028E&IG_01#inst1#{4d1e55b2}\0"
            .encode_utf16()
            .collect();
        let ds: Vec<u16> = "\\\\?\\HID#VID_054C&PID_0CE6#inst2#{4d1e55b2}\0"
            .encode_utf16()
            .collect();
        let h0 = Hid {
            vid: 0x045e,
            pid: 0x028e,
            key: 0,
            inst: 0x1001,
            controller: true,
        };
        let h1 = Hid {
            vid: 0x045e,
            pid: 0x028e,
            key: 0,
            inst: 0x1002,
            controller: true,
        };
        let hds = Hid {
            vid: 0x054c,
            pid: 0x0ce6,
            key: 0x2001,
            inst: 0x1003,
            controller: true,
        };

        let standby_snap = InputSnapshot {
            mode: InputMode::Virtual,
            flags: INPUT_FLAG_PAD_STANDBY,
            ..Default::default()
        };
        let no_standby_snap = InputSnapshot {
            mode: InputMode::Virtual,
            flags: 0,
            ..Default::default()
        };
        let connected_snap = InputSnapshot {
            mode: InputMode::Virtual,
            flags: INPUT_FLAG_PAD_STANDBY,
            pad: VirtualPad {
                connected: true,
                hid_key: 0x9999,
                ..Default::default()
            },
            ..Default::default()
        };
        let virtual_pad_snap = InputSnapshot {
            mode: InputMode::Virtual,
            flags: 0,
            pad: VirtualPad {
                connected: true,
                xinput_slot: None,
                hid_key: 0,
                ..Default::default()
            },
            ..Default::default()
        };
        let uncorrelated_xinput_snap = InputSnapshot {
            mode: InputMode::Virtual,
            flags: 0,
            pad: VirtualPad {
                connected: true,
                xinput_slot: Some(2),
                hid_key: 0,
                ..Default::default()
            },
            ..Default::default()
        };

        set_standby_anchor(None);
        assert!(
            !is_standby_anchor_path(&ig0, &h0, &no_standby_snap),
            "off when standby flag is clear"
        );
        assert!(
            !is_standby_anchor_path(&ig0, &h0, &connected_snap),
            "off once a matched HID pad is connected"
        );
        assert!(
            !is_standby_anchor_path(&ds, &hds, &standby_snap),
            "never expose non-&IG_ HID pads in standby"
        );
        assert!(
            is_standby_anchor_path(&ig0, &h0, &standby_snap),
            "first &IG_ pad locks as standby anchor"
        );
        assert!(
            is_standby_anchor_path(&ig0, &h0, &standby_snap),
            "same &IG_ anchor stays allowed"
        );
        assert!(
            !is_standby_anchor_path(&ig1, &h1, &standby_snap),
            "second &IG_ pad is refused"
        );
        assert!(
            is_standby_anchor_path(&ig0, &h0, &virtual_pad_snap),
            "pure virtual SHM pad keeps single &IG_ carrier anchor"
        );
        assert!(
            !is_standby_anchor_path(&ig1, &h1, &virtual_pad_snap),
            "pure virtual SHM pad refuses second &IG_ pad"
        );
        assert!(
            is_standby_anchor_path(&ig0, &h0, &uncorrelated_xinput_snap),
            "uncorrelated XInput pad (hid_key == 0) keeps single &IG_ carrier anchor"
        );
        assert!(
            !is_standby_anchor_path(&ig1, &h1, &uncorrelated_xinput_snap),
            "uncorrelated XInput pad refuses second &IG_ pad"
        );
        set_standby_anchor(None);
    }

    #[test]
    fn wine_steam_input_pipe_paths_parse_real_ids_and_slots() {
        let w = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
        let slot0 = w(r"\\.\pipe\HID#VID_045E&PID_028E&IG_00#054C&0CE6&0000#0#4321");
        let slot1 = w(r"\\.\pipe\HID#VID_045E&PID_028E&IG_00#054C&0CE6&0000#1#4321");
        let slot2 = w(r"\\.\pipe\HID#VID_045E&PID_028E&IG_00#VID_28DE&PID_11FF&REV_0100#2#9876");
        let other_pipe = w(r"\\.\pipe\peerparty_ipc_1234");

        assert!(is_hid_path(&slot0));
        assert!(hid_prefix(slot0.as_ptr().cast(), true));
        assert!(is_xinput_path(&slot0));
        assert!(!is_hid_path(&other_pipe));
        assert!(!hid_prefix(other_pipe.as_ptr().cast(), true));

        assert_eq!(xinput_ig_index(&slot0), Some(Some(0)));
        assert_eq!(xinput_ig_index(&slot1), Some(Some(1)));
        assert_eq!(xinput_ig_index(&slot2), Some(Some(2)));

        let h0 = of_path(&slot0).expect("slot 0 pipe path should synthesize Hid");
        let h1 = of_path(&slot1).expect("slot 1 pipe path should synthesize Hid");
        let h2 = of_path(&slot2).expect("slot 2 pipe path should synthesize Hid");
        assert_eq!((h0.vid, h0.pid, h0.controller), (0x054c, 0x0ce6, true));
        assert_eq!((h1.vid, h1.pid, h1.controller), (0x054c, 0x0ce6, true));
        assert_eq!((h2.vid, h2.pid, h2.controller), (0x28de, 0x11ff, true));
        assert!(h0.placed() && h1.placed() && h2.placed());
        assert_ne!(
            h0.inst, h1.inst,
            "identical controllers on distinct Steam Input slots must get distinct instance keys"
        );
        assert_eq!(of_path(&other_pipe), None);
    }

    #[test]
    fn wine_xinput_guid_and_thread_name_match_case_insensitively() {
        let w = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
        assert!(is_winexinput_path(&w(
            r"\\?\HID#VID_045E&PID_028E&IG_00#1&2&3#{6c53d5fd-6480-440f-b618-476750c5e1a6}"
        )));
        assert!(is_winexinput_path(&w(
            r"\\?\HID#VID_045E&PID_028E&IG_00#1&2&3#{6C53D5FD-6480-440F-B618-476750C5E1A6}"
        )));
        assert!(!is_winexinput_path(&w(
            r"\\?\HID#VID_045E&PID_028E&IG_00#1&2&3#{4d1e55b2-f16f-11cf-88cb-001111000030}"
        )));
        assert!(is_wine_xinput_thread_name(&w("wine_xinput_hid_update")));
        assert!(is_wine_xinput_thread_name(&w("WINE_XINPUT_HID_UPDATE")));
        assert!(!is_wine_xinput_thread_name(&w("wine_xinput_hid_update2")));
        assert!(!is_wine_xinput_thread_name(&w("game_input_thread")));
    }

    #[test]
    fn non_ig_wine_pipe_path_is_not_reported_as_xinput_ig() {
        let w = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
        let non_ig = w(r"\\.\pipe\HID#VID_054C&PID_0CE6#054C&0CE6&0000#0#4321");
        assert!(!is_xinput_path(&non_ig));
        assert_eq!(xinput_ig_index(&non_ig), None);
        let hid = of_path(&non_ig).expect("non-IG pipe path still synthesizes Hid");
        assert_eq!((hid.vid, hid.pid, hid.controller), (0x054c, 0x0ce6, true));
    }

    #[test]
    fn winexinput_handles_table_untracks_closed_handles_lock_free() {
        let handles = WinexinputHandles::new();
        assert!(!handles.contains(0));
        assert!(!handles.contains(usize::MAX));
        assert!(!handles.contains(0x120));

        handles.insert(0);
        handles.insert(usize::MAX);
        handles.insert(0x120);
        handles.insert(0x124);
        assert!(handles.contains(0x120));
        assert!(handles.contains(0x124));

        handles.remove(0x120);
        assert!(!handles.contains(0x120));
        assert!(handles.contains(0x124));

        // Duplicate inserts must not consume multiple slots.
        for _ in 0..WINEXINPUT_HANDLES_CAP {
            handles.insert(0x124);
        }
        handles.remove(0x124);
        assert!(!handles.contains(0x124));
    }
}
