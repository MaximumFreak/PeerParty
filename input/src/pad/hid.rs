use super::*;
use peerparty_base::sync::Mutex;
#[cfg(windows)]
use std::collections::HashSet;
use std::sync::Arc;
#[cfg(windows)]
use std::sync::LazyLock;
#[cfg(windows)]
use std::sync::atomic::{AtomicBool, Ordering};

/// Windows HID interface paths already probed and confirmed not to be supported
/// gamepads/wheels/flight-sticks, so fallback scans don't repeatedly open and query
/// keyboards, mice, headsets, and RGB controllers. Cleared on `WM_DEVICECHANGE` and
/// explicit `request_rescan()`.
#[cfg(windows)]
static NON_GAMEPADS: LazyLock<Mutex<HashSet<String>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

#[cfg(windows)]
pub(crate) fn clear_non_gamepads() {
    NON_GAMEPADS.lock().clear();
}

#[cfg(windows)]
fn mark_non_gamepad(path: String) {
    let mut cache = NON_GAMEPADS.lock();
    if cache.len() < 512 {
        cache.insert(path);
    }
}

/// XInput is Windows' alone.
#[cfg(not(windows))]
pub(super) fn xinput() -> Option<GetStateFn> {
    None
}

#[cfg(windows)]
pub(super) fn xinput_pair() -> (Option<GetStateFn>, Option<SetStateFn>) {
    use std::sync::OnceLock;
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    static PAIR: OnceLock<(Option<GetStateFn>, Option<SetStateFn>)> = OnceLock::new();
    *PAIR.get_or_init(|| {
        for dll in ["xinput1_4.dll", "xinput1_3.dll"] {
            let wide: Vec<u16> = dll.encode_utf16().chain(Some(0)).collect();
            // From System32 and nowhere else (see `only_system_dlls` in main.rs).
            let m = unsafe {
                LoadLibraryExW(
                    wide.as_ptr(),
                    std::ptr::null_mut(),
                    LOAD_LIBRARY_SEARCH_SYSTEM32,
                )
            };
            if m.is_null() {
                continue;
            }
            let get = unsafe { GetProcAddress(m, 100 as *const u8) }
                .or_else(|| unsafe { GetProcAddress(m, c"XInputGetState".as_ptr().cast()) });
            if let Some(f) = get {
                let set = unsafe { GetProcAddress(m, c"XInputSetState".as_ptr().cast()) }
                    .map(|s| unsafe { std::mem::transmute::<_, SetStateFn>(s) });
                return (
                    Some(unsafe { std::mem::transmute::<_, GetStateFn>(f) }),
                    set,
                );
            }
        }
        (None, None)
    })
}

pub(super) fn from_xinput(s: &[u8; STATE_LEN]) -> State {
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
    let buttons = map
        .iter()
        .filter(|(x, _)| w & x != 0)
        .fold(0, |b, (_, l)| b | l);
    let thumb = |at: usize| (i16::from_le_bytes([s[at], s[at + 1]]) as f32 / 32767.0).max(-1.0);
    let trigger = |v: u8| f32::from(v) / 255.0;
    State {
        buttons,
        lx: thumb(8),
        ly: thumb(10),
        rx: thumb(12),
        ry: thumb(14),
        lt: trigger(s[6]),
        rt: trigger(s[7]),
    }
}

/// A d-pad hat value (0 = up, clockwise, 8 or more = centred).
#[cfg(any(windows, test))]
pub(super) fn hat(v: u8) -> u32 {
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
pub(super) fn axis(v: u8) -> f32 {
    ((v as f32 - 128.0) / 127.0).max(-1.0)
}

/// An 8-bit trigger, 0..1.
#[cfg(any(windows, test))]
pub(super) fn trigger(v: u8) -> f32 {
    f32::from(v) / 255.0
}

/// A digital trigger (the Switch Pro's ZL / ZR): released or all the way.
#[cfg(any(windows, test))]
pub(super) fn pulled(down: bool) -> f32 {
    if down { 1.0 } else { 0.0 }
}

/// A value's logical range from a generic pad's report descriptor, and its size in bits.
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Range {
    pub(super) min: i32,
    pub(super) max: i32,
    pub(super) bits: u16,
}

#[cfg(any(windows, test))]
impl Range {
    pub(super) fn new(min: i32, max: i32, bits: u16) -> Range {
        // A maximum written in too few bytes (65535 as two) comes back negative: it
        // means the field's unsigned top.
        let max = if max < min && min >= 0 && (1..32).contains(&bits) {
            ((1i64 << bits) - 1) as i32
        } else {
            max
        };
        Range { min, max, bits }
    }

    /// The raw field as the number the descriptor means: a range below zero is
    /// two's complement in `bits`.
    pub(super) fn signed(self, v: u32) -> i64 {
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
pub(super) struct Ranges {
    pub(super) x: Option<Range>,
    pub(super) y: Option<Range>,
    /// Z / Rz: the right stick on most DirectInput pads.
    pub(super) z: Option<Range>,
    pub(super) rz: Option<Range>,
    /// Rx / Ry: the right stick on pads without Z / Rz.
    pub(super) rx: Option<Range>,
    pub(super) ry: Option<Range>,
    pub(super) hat: Option<Range>,
    /// Simulation Controls: Steering, Throttle, Brake, Accelerator, Clutch.
    pub(super) steering: Option<Range>,
    pub(super) throttle: Option<Range>,
    pub(super) brake: Option<Range>,
    pub(super) accel: Option<Range>,
    pub(super) clutch: Option<Range>,
}

/// A stick value as -1..1 across its range. Without one (a descriptor Windows
/// couldn't read), a guess: 8 or 16 bits, unsigned.
#[cfg(any(windows, test))]
pub(super) fn stick(v: u32, r: Option<Range>) -> f32 {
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
pub(super) fn hat_in(v: u32, r: Option<Range>) -> u32 {
    let Some(r) = r else {
        return hat(v.min(255) as u8);
    };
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
pub(super) fn value_range(pre: isize, page: u16, usage: u16) -> Option<Range> {
    use windows_sys::Win32::Devices::HumanInterfaceDevice::{
        HIDP_VALUE_CAPS, HidP_GetSpecificValueCaps, HidP_Input,
    };
    let mut caps: [HIDP_VALUE_CAPS; 4] = unsafe { std::mem::zeroed() };
    let mut n = caps.len() as u16;
    let rc = unsafe {
        HidP_GetSpecificValueCaps(HidP_Input, page, 0, usage, caps.as_mut_ptr(), &mut n, pre)
    };
    (rc == 0x0011_0000 && n >= 1)
        .then(|| Range::new(caps[0].LogicalMin, caps[0].LogicalMax, caps[0].BitSize))
}

/// DualShock 4 / DualSense in their common layout: sticks at 0..4, buttons from `b`,
/// the triggers' travel at `t` and `t + 1`.
#[cfg(any(windows, test))]
pub(super) fn playstation(r: &[u8], b: usize, t: usize) -> Option<State> {
    if r.len() < (b + 3).max(t + 2) {
        return None;
    }
    let (b0, b1, b2) = (r[b], r[b + 1], r[b + 2]);
    let mut buttons = hat(b0 & 0x0f);
    let face = [(0x10, WEST), (0x20, SOUTH), (0x40, EAST), (0x80, NORTH)];
    buttons |= face
        .iter()
        .filter(|(x, _)| b0 & x != 0)
        .fold(0, |a, (_, l)| a | l);
    let more = [
        (0x01, LB),
        (0x02, RB),
        (0x10, BACK),
        (0x20, START),
        (0x40, LSTICK),
        (0x80, RSTICK),
    ];
    buttons |= more
        .iter()
        .filter(|(x, _)| b1 & x != 0)
        .fold(0, |a, (_, l)| a | l);
    if b2 & 0x01 != 0 {
        buttons |= HOME;
    }
    Some(State {
        buttons,
        lx: axis(r[0]),
        ly: -axis(r[1]),
        rx: axis(r[2]),
        ry: -axis(r[3]),
        lt: trigger(r[t]),
        rt: trigger(r[t + 1]),
    })
}

/// Parses one input report from a known pad. `report` starts with the report id.
#[cfg(any(windows, test))]
pub(super) fn parse_known(vid: u16, pid: u16, report: &[u8]) -> Option<State> {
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
                let map0 = [
                    (0x01, SOUTH),
                    (0x02, EAST),
                    (0x04, WEST),
                    (0x08, NORTH),
                    (0x10, LB),
                    (0x20, RB),
                ];
                buttons |= map0
                    .iter()
                    .filter(|(x, _)| b0 & x != 0)
                    .fold(0, |a, (_, l)| a | l);
                let map1 = [
                    (0x01, BACK),
                    (0x02, START),
                    (0x04, LSTICK),
                    (0x08, RSTICK),
                    (0x10, HOME),
                ];
                buttons |= map1
                    .iter()
                    .filter(|(x, _)| b1 & x != 0)
                    .fold(0, |a, (_, l)| a | l);
                // The sticks after the hat: four 16-bit values, centred on 0x8000, down
                // positive.
                let at = |i: usize| {
                    ((f32::from(u16::from_le_bytes([r[i], r[i + 1]])) - 32768.0) / 32767.0)
                        .clamp(-1.0, 1.0)
                };
                let (lx, ly, rx, ry) = if r.len() >= 11 {
                    (at(3), -at(5), at(7), -at(9))
                } else {
                    (0.0, 0.0, 0.0, 0.0)
                };
                Some(State {
                    buttons,
                    lx,
                    ly,
                    rx,
                    ry,
                    lt: pulled(b0 & 0x40 != 0),
                    rt: pulled(b0 & 0x80 != 0),
                })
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
                let buttons = map
                    .iter()
                    .filter(|(v, x, _)| v & x != 0)
                    .fold(0, |a, (_, _, l)| a | l);
                // Each stick: two 12-bit values packed in three bytes, up positive.
                let stick_at = |at: usize| {
                    let raw_x = u16::from(r[at]) | (u16::from(r[at + 1] & 0x0f) << 8);
                    let raw_y = u16::from(r[at + 1] >> 4) | (u16::from(r[at + 2]) << 4);
                    let unit = |v: u16| ((v as f32 - 2048.0) / 1400.0).clamp(-1.0, 1.0);
                    (unit(raw_x), unit(raw_y))
                };
                let (lx, ly) = stick_at(5);
                let (rx, ry) = stick_at(8);
                Some(State {
                    buttons,
                    lx,
                    ly,
                    rx,
                    ry,
                    lt: pulled(left & 0x80 != 0),
                    rt: pulled(right & 0x80 != 0),
                })
            }
            _ => None,
        },
        _ => None,
    }
}

/// Classifies a HID controller by its top-level usage, simulation axes, and product name.
#[cfg(any(windows, test))]
pub(super) fn classify_kind(
    usage_page: u16,
    usage: u16,
    product: &str,
    has_steering: bool,
    has_throttle: bool,
) -> DeviceKind {
    if usage_page == 0x02 {
        return match usage {
            0x02 => DeviceKind::Wheel,
            0x01 | 0x05 => DeviceKind::FlightStick,
            _ => DeviceKind::Joystick,
        };
    }
    let lower = product.to_ascii_lowercase();
    if has_steering
        || [
            "wheel", "driving", "racing", "pedals", "g29", "g920", "g923", "t300", "t150", "t248",
            "fanatec", "moza", "simagic",
        ]
        .iter()
        .any(|k| lower.contains(k))
    {
        return DeviceKind::Wheel;
    }
    if [
        "flight", "hotas", "throttle", "yoke", "rudder", "t.16000", "warthog", "virpil", "vkb",
        "x52", "x56",
    ]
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
pub(super) fn is_supported_hid_usage(usage_page: u16, usage: u16) -> bool {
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
pub(super) fn scan_hid(list: &Arc<Mutex<Vec<Hid>>>, threads: &Arc<Threads>) {
    crate::linux_pads::scan(list, threads);
}

/// Whether an `&IG_` HID correlation entry should be retained on a HID rescan.
/// Metadata-only (`!readable`) entries have no reader thread to clear `alive` on
/// disconnect, so they must be pruned once their device path disappears from `hid_paths()`.
#[cfg(any(windows, test))]
pub(super) fn should_keep_ig(
    alive: bool,
    readable: bool,
    path: &str,
    present_paths: &[String],
) -> bool {
    alive && (readable || present_paths.iter().any(|p| p == path))
}

#[cfg(windows)]
pub(super) fn scan_hid(
    list: &Arc<Mutex<Vec<Hid>>>,
    x_ig: &Arc<Mutex<Vec<IgHid>>>,
    threads: &Arc<Threads>,
) {
    let paths = hid_paths();
    {
        let mut ig = x_ig.lock();
        ig.retain(|h| {
            let keep = should_keep_ig(h.alive.load(Ordering::Acquire), h.readable, &h.path, &paths);
            if !keep {
                h.alive.store(false, Ordering::Release);
            }
            keep
        });
    }
    for path in paths {
        if threads.stopping() {
            return;
        }
        if NON_GAMEPADS.lock().contains(&path) {
            continue;
        }
        if path.to_ascii_lowercase().contains("ig_") {
            if !x_ig
                .lock()
                .iter()
                .any(|h| h.path == path && h.alive.load(Ordering::Acquire) && h.readable)
            {
                open_ig_hid(x_ig, threads, path);
            }
            continue;
        }
        if list
            .lock()
            .iter()
            .any(|h| h.alive.load(Ordering::Acquire) && h.path == path)
        {
            continue;
        }
        open_hid(list, threads, path);
    }
}

/// Extracts the two-digit `&IG_XX` index from an XInput HID interface path (`0..4`).
#[cfg(any(windows, test))]
#[cfg_attr(
    not(windows),
    allow(dead_code, reason = "used only on Windows targets")
)]
pub(super) fn ig_index_in_path(path: &str) -> Option<u8> {
    let lower = path.to_ascii_lowercase();
    let at = lower.find("&ig_")? + 4;
    let digits = lower.get(at..at + 2)?;
    u8::from_str_radix(digits, 16).ok().filter(|&n| n < 4)
}

/// Opens an XInput controller's `&IG_` HID interface purely for slot-to-HID correlation
/// (`correlate_xinput_hid`), never as a standalone `Seat::Device`.
#[cfg(windows)]
pub(super) fn open_ig_hid(list: &Arc<Mutex<Vec<IgHid>>>, threads: &Arc<Threads>, path: String) {
    use windows_sys::Win32::Devices::HumanInterfaceDevice::{
        HIDD_ATTRIBUTES, HIDP_CAPS, HIDP_STATUS_SUCCESS, HidD_FreePreparsedData,
        HidD_GetAttributes, HidD_GetPreparsedData, HidP_GetCaps,
    };
    use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_READ, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
    let (h, readable) = {
        let rw = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        };
        if rw != INVALID_HANDLE_VALUE {
            (rw, true)
        } else {
            let ro = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    0,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    0,
                    std::ptr::null_mut(),
                )
            };
            if ro == INVALID_HANDLE_VALUE {
                return;
            }
            (ro, false)
        }
    };
    let mut attr: HIDD_ATTRIBUTES = unsafe { std::mem::zeroed() };
    attr.Size = size_of::<HIDD_ATTRIBUTES>() as u32;
    let mut pre = 0isize;
    if !unsafe { HidD_GetAttributes(h, &mut attr) }
        || !unsafe { HidD_GetPreparsedData(h, &mut pre) }
    {
        unsafe { CloseHandle(h) };
        return;
    }
    let mut caps: HIDP_CAPS = unsafe { std::mem::zeroed() };
    if unsafe { HidP_GetCaps(pre, &mut caps) } != HIDP_STATUS_SUCCESS {
        unsafe { HidD_FreePreparsedData(pre) };
        unsafe { CloseHandle(h) };
        return;
    }
    if !is_supported_hid_usage(caps.UsagePage, caps.Usage) || caps.InputReportByteLength == 0 {
        unsafe { HidD_FreePreparsedData(pre) };
        unsafe { CloseHandle(h) };
        mark_non_gamepad(path);
        return;
    }
    let inst_key =
        peerparty_protocol::input_shm::hid_instance_key(attr.VendorID, attr.ProductID, &path)
            .unwrap_or(0);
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
        let mut ig = list.lock();
        if !ig
            .iter()
            .any(|e| e.path == path && e.alive.load(Ordering::Acquire))
        {
            ig.push(IgHid {
                path,
                vid: attr.VendorID,
                pid: attr.ProductID,
                product,
                ig_index,
                inst_key,
                state,
                alive,
                readable: false,
            });
        }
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
    let (h_raw, stop, reader_alive, reader_state) =
        (h as usize, threads.clone(), alive.clone(), state.clone());
    {
        let mut ig = list.lock();
        ig.retain(|e| e.path != path || e.readable);
        ig.push(IgHid {
            path,
            vid: attr.VendorID,
            pid: attr.ProductID,
            product,
            ig_index,
            inst_key,
            state,
            alive: alive.clone(),
            readable: true,
        });
    }
    let read = move || {
        let mut buf = vec![0u8; len.max(64)];
        while !stop.stopping() {
            let mut got = 0u32;
            let ok = unsafe {
                windows_sys::Win32::Storage::FileSystem::ReadFile(
                    h_raw as _,
                    buf.as_mut_ptr(),
                    len as u32,
                    &mut got,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 || got == 0 {
                break;
            }
            if let Some(s) = parse_generic(pre, ranges, &buf[..got as usize]) {
                *reader_state.lock() = s;
            }
        }
        reader_alive.store(false, Ordering::Relaxed);
        unsafe { HidD_FreePreparsedData(pre) };
        unsafe { CloseHandle(h_raw as _) };
    };
    if !threads.spawn("peerparty-ig-hid", read) {
        list.lock().retain(|e| !Arc::ptr_eq(&e.alive, &alive));
        unsafe { HidD_FreePreparsedData(pre) };
        unsafe { CloseHandle(h) };
    }
}

/// Every HID device's path.
#[cfg(windows)]
pub(super) fn hid_paths() -> Vec<String> {
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
        DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, SP_DEVICE_INTERFACE_DATA,
        SP_DEVICE_INTERFACE_DETAIL_DATA_W, SetupDiDestroyDeviceInfoList,
        SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
    };
    use windows_sys::Win32::Devices::HumanInterfaceDevice::HidD_GetHidGuid;
    let mut guid = unsafe { std::mem::zeroed() };
    unsafe { HidD_GetHidGuid(&mut guid) };
    let set = unsafe {
        SetupDiGetClassDevsW(
            &guid,
            std::ptr::null(),
            std::ptr::null_mut(),
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
    };
    if set as isize == -1 {
        return Vec::new();
    }
    let mut paths = Vec::new();
    for i in 0.. {
        let mut iface: SP_DEVICE_INTERFACE_DATA = unsafe { std::mem::zeroed() };
        iface.cbSize = size_of::<SP_DEVICE_INTERFACE_DATA>() as u32;
        if unsafe { SetupDiEnumDeviceInterfaces(set, std::ptr::null(), &guid, i, &mut iface) } == 0
        {
            break;
        }
        let mut buf = vec![0u32; 256];
        let detail = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
        unsafe { (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32 };
        if unsafe {
            SetupDiGetDeviceInterfaceDetailW(
                set,
                &iface,
                detail,
                std::mem::size_of_val(buf.as_slice()) as u32,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        } == 0
        {
            continue;
        }
        let p = unsafe { std::ptr::addr_of!((*detail).DevicePath) } as *const u16;
        let mut n = 0;
        while unsafe { *p.add(n) } != 0 && n < 500 {
            n += 1;
        }
        paths.push(String::from_utf16_lossy(unsafe {
            std::slice::from_raw_parts(p, n)
        }));
    }
    unsafe { SetupDiDestroyDeviceInfoList(set) };
    paths
}

#[cfg(windows)]
pub(super) fn open_hid(list: &Arc<Mutex<Vec<Hid>>>, threads: &Arc<Threads>, path: String) {
    use windows_sys::Win32::Devices::HumanInterfaceDevice::{
        HIDD_ATTRIBUTES, HIDP_CAPS, HIDP_STATUS_SUCCESS, HidD_FreePreparsedData,
        HidD_GetAttributes, HidD_GetPreparsedData, HidP_GetCaps,
    };
    use windows_sys::Win32::Foundation::{GENERIC_READ, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
    let h = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE {
        // Keyboards and mice reject `GENERIC_READ` on Windows, so probe metadata-only
        // (`dwDesiredAccess = 0`) to classify and cache non-gamepad HID collections
        // without falsely caching transiently busy gamepads.
        let ro = unsafe {
            CreateFileW(
                wide.as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        };
        if ro != INVALID_HANDLE_VALUE {
            let mut pre = 0isize;
            if unsafe { HidD_GetPreparsedData(ro, &mut pre) } {
                let mut caps: HIDP_CAPS = unsafe { std::mem::zeroed() };
                let non_gamepad = unsafe { HidP_GetCaps(pre, &mut caps) } == HIDP_STATUS_SUCCESS
                    && (!is_supported_hid_usage(caps.UsagePage, caps.Usage)
                        || caps.InputReportByteLength == 0);
                unsafe { HidD_FreePreparsedData(pre) };
                if non_gamepad {
                    mark_non_gamepad(path);
                }
            }
            unsafe { windows_sys::Win32::Foundation::CloseHandle(ro) };
        }
        return;
    }
    let close = || unsafe { windows_sys::Win32::Foundation::CloseHandle(h) };
    let mut attr: HIDD_ATTRIBUTES = unsafe { std::mem::zeroed() };
    attr.Size = size_of::<HIDD_ATTRIBUTES>() as u32;
    let mut pre = 0isize;
    if !unsafe { HidD_GetAttributes(h, &mut attr) }
        || !unsafe { HidD_GetPreparsedData(h, &mut pre) }
    {
        close();
        return;
    }
    let mut caps: HIDP_CAPS = unsafe { std::mem::zeroed() };
    if unsafe { HidP_GetCaps(pre, &mut caps) } != HIDP_STATUS_SUCCESS {
        unsafe { HidD_FreePreparsedData(pre) };
        close();
        return;
    }
    if !is_supported_hid_usage(caps.UsagePage, caps.Usage) || caps.InputReportByteLength == 0 {
        unsafe { HidD_FreePreparsedData(pre) };
        close();
        mark_non_gamepad(path);
        return;
    }
    let state = Arc::new(Mutex::new(State::default()));
    let alive = Arc::new(AtomicBool::new(true));
    let serial = serial_of(h);
    let serial_key = if serial.trim().is_empty() {
        0
    } else {
        peerparty_protocol::input_shm::hid_key(attr.VendorID, attr.ProductID, &serial)
    };
    let inst_key =
        peerparty_protocol::input_shm::hid_instance_key(attr.VendorID, attr.ProductID, &path)
            .unwrap_or(0);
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
    let kind = classify_kind(
        caps.UsagePage,
        caps.Usage,
        &product,
        ranges.steering.is_some(),
        ranges.throttle.is_some(),
    );
    let name: Arc<str> = Arc::from(format!("HID {:04x}:{:04x}", attr.VendorID, attr.ProductID));
    let entry = Hid {
        path,
        vid: attr.VendorID,
        pid: attr.ProductID,
        name,
        product,
        style: style_of(attr.VendorID),
        kind,
        state: state.clone(),
        alive: alive.clone(),
        home: true,
        stick: 0,
        serial_key,
        inst_key,
    };
    let (vid, pid, len) = (
        attr.VendorID,
        attr.ProductID,
        caps.InputReportByteLength as usize,
    );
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
                windows_sys::Win32::Storage::FileSystem::ReadFile(
                    h as _,
                    buf.as_mut_ptr(),
                    len as u32,
                    &mut got,
                    std::ptr::null_mut(),
                )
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
                super::publish_hid_state(&state, s);
            }
        }
        super::publish_hid_state(&state, State::default());
        alive.store(false, Ordering::Relaxed);
        unsafe { HidD_FreePreparsedData(pre) };
        unsafe { windows_sys::Win32::Foundation::CloseHandle(h as _) };
    };
    list.lock().push(entry);
    if !threads.spawn("peerparty-pad-hid", read) {
        // Stopping, or no thread: the reader never ran, so the device is taken off the
        // list and its handles are freed here.
        list.lock().retain(|e| !Arc::ptr_eq(&e.alive, &alive));
        unsafe { HidD_FreePreparsedData(pre) };
        unsafe { windows_sys::Win32::Foundation::CloseHandle(h as _) };
    }
}

/// A HID device's product name ("Controller (XBOX 360 For Windows)"), empty when it has
/// none.
#[cfg(windows)]
pub(super) fn product_of(h: windows_sys::Win32::Foundation::HANDLE) -> String {
    let mut buf = [0u16; 128];
    let ok = unsafe {
        windows_sys::Win32::Devices::HumanInterfaceDevice::HidD_GetProductString(
            h,
            buf.as_mut_ptr().cast(),
            (buf.len() * 2) as u32,
        )
    };
    if !ok {
        return String::new();
    }
    let n = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..n]).trim().to_string()
}

/// An XInput controller's USB ids, from `XInputGetCapabilitiesEx` (xinput1_4's ordinal
/// 108, which XInputGetCapabilities lacks them in).
#[cfg(windows)]
pub(super) fn xinput_ids(slot: u32) -> Option<(u16, u16)> {
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    type CapsEx = unsafe extern "system" fn(u32, u32, u32, *mut [u8; 32]) -> u32;
    static CAPS_EX: std::sync::OnceLock<Option<CapsEx>> = std::sync::OnceLock::new();
    let f = (*CAPS_EX.get_or_init(|| {
        let wide: Vec<u16> = "xinput1_4.dll".encode_utf16().chain(Some(0)).collect();
        let m = unsafe {
            LoadLibraryExW(
                wide.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if m.is_null() {
            return None;
        }
        unsafe { GetProcAddress(m, 108 as *const u8).map(|p| std::mem::transmute::<_, CapsEx>(p)) }
    }))?;
    // XINPUT_CAPABILITIES_EX (32 bytes): XINPUT_CAPABILITIES (20), VID (2), PID (2), version (2), unk1 (2), unk2 (4).
    let mut caps = [0u8; 32];
    (unsafe { f(1, slot, 0, &mut caps) } == 0).then(|| {
        (
            u16::from_le_bytes([caps[20], caps[21]]),
            u16::from_le_bytes([caps[22], caps[23]]),
        )
    })
}

/// The product name of the XInput-side HID device (`IG_` in its path) with these ids:
/// what Windows calls an XInput controller ("Controller (XBOX 360 For Windows)").
#[cfg(windows)]
pub(super) fn xinput_product(vid: u16, pid: u16) -> Option<String> {
    use windows_sys::Win32::Devices::HumanInterfaceDevice::{HIDD_ATTRIBUTES, HidD_GetAttributes};
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    hid_paths()
        .into_iter()
        .filter(|p| p.to_ascii_lowercase().contains("ig_"))
        .find_map(|path| {
            let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
            // No access asked: enough for its attributes and strings, and never refused.
            let h = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    0,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    0,
                    std::ptr::null_mut(),
                )
            };
            if h == INVALID_HANDLE_VALUE {
                return None;
            }
            let mut attr: HIDD_ATTRIBUTES = unsafe { std::mem::zeroed() };
            attr.Size = size_of::<HIDD_ATTRIBUTES>() as u32;
            let ok = unsafe { HidD_GetAttributes(h, &mut attr) }
                && attr.VendorID == vid
                && attr.ProductID == pid;
            let name = if ok { product_of(h) } else { String::new() };
            unsafe { CloseHandle(h) };
            (!name.is_empty()).then_some(name)
        })
}

/// A controller's name for a player: its product name without the "Controller ( )"
/// Windows wraps some in, else one for its kind (gamepad, wheel, flight stick, joystick).
pub fn friendly_name_for(product: &str, style: Style, kind: DeviceKind) -> String {
    let p = product.trim();
    let p = p
        .strip_prefix("Controller (")
        .and_then(|r| r.strip_suffix(')'))
        .unwrap_or(p)
        .trim();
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
pub(super) fn serial_of(h: windows_sys::Win32::Foundation::HANDLE) -> String {
    let mut buf = [0u16; 128];
    let ok = unsafe {
        windows_sys::Win32::Devices::HumanInterfaceDevice::HidD_GetSerialNumberString(
            h,
            buf.as_mut_ptr().cast(),
            (buf.len() * 2) as u32,
        )
    };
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
pub(super) fn parse_generic(pre: isize, ranges: Ranges, report: &[u8]) -> Option<State> {
    use windows_sys::Win32::Devices::HumanInterfaceDevice::{
        HidP_GetUsageValue, HidP_GetUsages, HidP_Input,
    };
    let mut usages = [0u16; 32];
    let mut n = usages.len() as u32;
    let rc = unsafe {
        HidP_GetUsages(
            HidP_Input,
            0x09,
            0,
            usages.as_mut_ptr(),
            &mut n,
            pre,
            report.as_ptr() as *mut _,
            report.len() as u32,
        )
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
            HidP_GetUsages(
                HidP_Input,
                page,
                0,
                other.as_mut_ptr(),
                &mut m,
                pre,
                report.as_ptr() as *mut _,
                report.len() as u32,
            )
        };
        if rc == 0x0011_0000 && other[..m as usize].contains(&usage) {
            buttons |= HOME;
        }
    }
    let value = |usage: u16| -> Option<u32> {
        let mut v = 0u32;
        let rc = unsafe {
            HidP_GetUsageValue(
                HidP_Input,
                0x01,
                0,
                usage,
                &mut v,
                pre,
                report.as_ptr() as *mut _,
                report.len() as u32,
            )
        };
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
        let rc = unsafe {
            HidP_GetUsageValue(
                HidP_Input,
                0x02,
                0,
                usage,
                &mut v,
                pre,
                report.as_ptr() as *mut _,
                report.len() as u32,
            )
        };
        (rc == 0x0011_0000).then_some(v)
    };
    let (mut lx, ly) = pair(0x30, ranges.x, 0x31, ranges.y).unwrap_or_else(|| {
        let x = value(0x30).map(|v| stick(v, ranges.x)).unwrap_or(0.0);
        let y = value(0x31).map(|v| -stick(v, ranges.y)).unwrap_or(0.0);
        (x, y)
    });
    if ranges.x.is_none()
        && let Some(sv) = sim_raw(0xC8)
    {
        lx = stick(sv, ranges.steering);
    }
    let rxry = ranges.rx.is_some() && ranges.ry.is_some();
    let right = if ranges.z.is_some() && ranges.rz.is_some() && !rxry {
        pair(0x32, ranges.z, 0x35, ranges.rz)
    } else {
        pair(0x33, ranges.rx, 0x34, ranges.ry)
    };
    let (rx, ry) = right.unwrap_or_default();
    let sim =
        |usage: u16, r: Option<Range>| -> Option<f32> { sim_raw(usage).map(|v| pulled_by(v, r)) };
    let (lt, rt) = if ranges.brake.is_some() || ranges.accel.is_some() {
        (
            sim(0xC5, ranges.brake).unwrap_or(0.0),
            sim(0xC4, ranges.accel).unwrap_or(0.0),
        )
    } else if ranges.throttle.is_some() {
        (
            sim(0xC6, ranges.clutch).unwrap_or(0.0),
            sim(0xBB, ranges.throttle).unwrap_or(0.0),
        )
    } else if rxry && ranges.z.is_some() && ranges.rz.is_some() {
        (
            value(0x32).map_or(0.0, |v| pulled_by(v, ranges.z)),
            value(0x35).map_or(0.0, |v| pulled_by(v, ranges.rz)),
        )
    } else if rxry && ranges.z.is_some() {
        value(0x32).map_or((0.0, 0.0), |v| shared_triggers(stick(v, ranges.z)))
    } else {
        (0.0, 0.0)
    };
    Some(State {
        buttons,
        lx,
        ly,
        rx,
        ry,
        lt,
        rt,
    })
}

/// A trigger axis, 0 at the bottom of its range to 1 at the top. Without a range, a
/// guess: 8 or 16 bits.
#[cfg(any(windows, test))]
pub(super) fn pulled_by(v: u32, r: Option<Range>) -> f32 {
    match r {
        Some(r) if r.max > r.min => {
            ((r.signed(v).clamp(r.min as i64, r.max as i64) - r.min as i64) as f64
                / (r.max as f64 - r.min as f64)) as f32
        }
        _ if v <= 255 => trigger(v as u8),
        _ => (v as f32 / 65535.0).clamp(0.0, 1.0),
    }
}

/// Both triggers on one axis (`stick`'s -1..1): the left one above its middle, the
/// right one below.
#[cfg(any(windows, test))]
pub(super) fn shared_triggers(z: f32) -> (f32, f32) {
    (z.max(0.0), (-z).max(0.0))
}
