use super::*;
#[cfg(windows)]
use crate::pad_common::style_of;
use peerparty_base::sync::Mutex;
#[cfg(windows)]
use std::collections::HashSet;
use std::sync::Arc;
#[cfg(windows)]
use std::sync::LazyLock;
#[cfg(windows)]
use std::sync::atomic::{AtomicBool, Ordering};

#[path = "hid_parse.rs"]
mod hid_parse;
#[cfg(windows)]
use hid_parse::Ranges;
pub use hid_parse::friendly_name_for;
pub(super) use hid_parse::from_xinput;
#[cfg(test)]
pub(super) use hid_parse::{Range, hat_in, pulled_by, shared_triggers, stick};
#[cfg(any(windows, test))]
pub(super) use hid_parse::{classify_kind, is_supported_hid_usage, parse_known, should_keep_ig};

#[cfg(windows)]
#[path = "hid_win.rs"]
mod hid_win;
#[cfg(windows)]
pub(super) use hid_win::{
    has_button_usage, hid_paths, open_ig_hid, parse_generic, product_of, serial_of, value_range,
    xinput_ids, xinput_product,
};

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
            // SAFETY: `wide` is null-terminated UTF-16 and search is restricted to System32.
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
            // SAFETY: `m` is a loaded XInput DLL; ordinal 100 is `XInputGetStateEx`.
            let get = unsafe { GetProcAddress(m, 100 as *const u8) }.or_else(|| {
                // SAFETY: `m` is a loaded XInput DLL and the symbol name is null-terminated.
                unsafe { GetProcAddress(m, c"XInputGetState".as_ptr().cast()) }
            });
            if let Some(f) = get {
                // SAFETY: `m` is a loaded XInput DLL and the symbol name is null-terminated.
                let set =
                    unsafe { GetProcAddress(m, c"XInputSetState".as_ptr().cast()) }.map(|s| {
                        // SAFETY: `XInputSetState` in XInput DLLs matches `SetStateFn`.
                        unsafe {
                            std::mem::transmute::<unsafe extern "system" fn() -> isize, SetStateFn>(
                                s,
                            )
                        }
                    });
                // SAFETY: `XInputGetStateEx`/`XInputGetState` in XInput DLLs matches `GetStateFn`.
                let get_fn = unsafe {
                    std::mem::transmute::<unsafe extern "system" fn() -> isize, GetStateFn>(f)
                };
                return (Some(get_fn), set);
            }
        }
        (None, None)
    })
}

/// Linux's controllers are its evdev devices.
#[cfg(unix)]
pub(super) fn scan_hid(list: &Arc<Mutex<Vec<Hid>>>, threads: &Arc<Threads>) {
    crate::linux_pads::scan(list, threads);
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
    let non_gamepads: HashSet<String> = NON_GAMEPADS.lock().clone();
    let active_ig: HashSet<String> = x_ig
        .lock()
        .iter()
        .filter(|h| h.alive.load(Ordering::Acquire) && h.readable)
        .map(|h| h.path.clone())
        .collect();
    let active_list: HashSet<String> = list
        .lock()
        .iter()
        .filter(|h| h.alive.load(Ordering::Acquire))
        .map(|h| h.path.clone())
        .collect();
    for path in paths {
        if threads.stopping() {
            return;
        }
        if non_gamepads.contains(&path) {
            continue;
        }
        if path
            .as_bytes()
            .windows(3)
            .any(|w| w.eq_ignore_ascii_case(b"ig_"))
        {
            if !active_ig.contains(&path) {
                open_ig_hid(x_ig, threads, path);
            }
            continue;
        }
        if active_list.contains(&path) {
            continue;
        }
        open_hid(list, threads, path);
    }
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
    // SAFETY: `wide` is null-terminated UTF-16 for an existing HID device interface path.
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
        // SAFETY: `wide` is null-terminated UTF-16 and metadata-only open requests no access.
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
            // SAFETY: `ro` is a valid HID handle; `pre` is freed below if this succeeds.
            let got_pre = unsafe { HidD_GetPreparsedData(ro, &mut pre) };
            if got_pre {
                // SAFETY: `HIDP_CAPS` is a plain C struct where zero-initialization is valid.
                let mut caps: HIDP_CAPS = unsafe { std::mem::zeroed() };
                // SAFETY: `pre` is a live preparsed data handle from `HidD_GetPreparsedData`.
                let caps_rc = unsafe { HidP_GetCaps(pre, &mut caps) };
                let non_gamepad = caps_rc == HIDP_STATUS_SUCCESS
                    && (!is_supported_hid_usage(caps.UsagePage, caps.Usage)
                        || caps.InputReportByteLength == 0);
                // SAFETY: `pre` is owned by this block and freed once.
                unsafe { HidD_FreePreparsedData(pre) };
                if non_gamepad {
                    mark_non_gamepad(path);
                }
            }
            // SAFETY: `ro` is an owned handle opened by `CreateFileW` above.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(ro) };
        }
        return;
    }
    let close = || {
        // SAFETY: `h` is an owned handle opened by `CreateFileW` above and closed once on failure.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(h) }
    };
    // SAFETY: `HIDD_ATTRIBUTES` is a plain C struct where zero-initialization is valid.
    let mut attr: HIDD_ATTRIBUTES = unsafe { std::mem::zeroed() };
    attr.Size = size_of::<HIDD_ATTRIBUTES>() as u32;
    let mut pre = 0isize;
    // SAFETY: `h` is a valid HID handle and `attr.Size` matches `size_of::<HIDD_ATTRIBUTES>()`.
    let got_attr = unsafe { HidD_GetAttributes(h, &mut attr) };
    // SAFETY: `h` is a valid HID handle; `pre` receives an owned preparsed data handle on success.
    let got_pre = got_attr && unsafe { HidD_GetPreparsedData(h, &mut pre) };
    if !got_attr || !got_pre {
        close();
        return;
    }
    // SAFETY: `HIDP_CAPS` is a plain C struct where zero-initialization is valid.
    let mut caps: HIDP_CAPS = unsafe { std::mem::zeroed() };
    // SAFETY: `pre` is a live preparsed data handle from `HidD_GetPreparsedData`.
    let caps_rc = unsafe { HidP_GetCaps(pre, &mut caps) };
    if caps_rc != HIDP_STATUS_SUCCESS {
        // SAFETY: `pre` is owned here and freed before closing `h`.
        unsafe { HidD_FreePreparsedData(pre) };
        close();
        return;
    }
    if !is_supported_hid_usage(caps.UsagePage, caps.Usage) || caps.InputReportByteLength == 0 {
        // SAFETY: `pre` is owned here and freed before closing `h`.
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
    let home_usages = (
        has_button_usage(pre, 0x01, 0x85),
        has_button_usage(pre, 0x0C, 0x223),
    );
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
        let mut prev_report = Vec::new();
        // A generic pad's trigger axes count only if they rest at the bottom of their
        // range in its first report: an axis that's really a stick's rests half way,
        // and would read as a trigger held half down. Racing wheels whose pedals rest
        // inverted at the top (1.0 released -> 0.0 pressed) flip their pedal polarity.
        let mut triggers_mode: Option<u8> = None; // 0 = dropped, 1 = normal, 2 = inverted
        // Ends when the device goes, or when `Pads` is dropped (`Threads::stop_all`
        // cancels a read that waits).
        while !stop.stopping() {
            let mut got = 0u32;
            // SAFETY: `h` is owned by this reader thread and `buf` has at least `len` bytes.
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
            let Some(report) = buf.get(..got as usize) else {
                continue;
            };
            if prev_report.as_slice() == report {
                continue;
            }
            prev_report.clear();
            prev_report.extend_from_slice(report);
            let parsed = parse_known(vid, pid, report).or_else(|| {
                let mut s = parse_generic(pre, ranges, home_usages, report)?;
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
        // SAFETY: `pre` and `h` ownership transferred to this reader thread and are freed once.
        unsafe {
            HidD_FreePreparsedData(pre);
            windows_sys::Win32::Foundation::CloseHandle(h as _);
        }
    };
    list.lock().push(entry);
    if !threads.spawn("peerparty-pad-hid", read) {
        // Stopping, or no thread: the reader never ran, so the device is taken off the
        // list and its handles are freed here.
        list.lock().retain(|e| !Arc::ptr_eq(&e.alive, &alive));
        // SAFETY: Reader thread did not start, so `pre` and `h` remain owned here.
        unsafe {
            HidD_FreePreparsedData(pre);
            windows_sys::Win32::Foundation::CloseHandle(h as _);
        }
    }
}
