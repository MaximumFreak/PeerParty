use super::super::*;
use super::hid_parse::{
    Range, Ranges, hat_in, ig_index_in_path, is_supported_hid_usage, pulled_by, shared_triggers,
    stick,
};
use super::mark_non_gamepad;
use peerparty_base::sync::Mutex;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// The logical range of usage `page`:`usage` in a pad's input reports.
pub(in crate::pad) fn value_range(pre: isize, page: u16, usage: u16) -> Option<Range> {
    use windows_sys::Win32::Devices::HumanInterfaceDevice::{
        HIDP_VALUE_CAPS, HidP_GetSpecificValueCaps, HidP_Input,
    };
    // SAFETY: `HIDP_VALUE_CAPS` is a plain C struct where zero-initialization is valid.
    let mut caps: [HIDP_VALUE_CAPS; 4] = unsafe { std::mem::zeroed() };
    let mut n = caps.len() as u16;
    // SAFETY: `pre` is a live preparsed data handle and `caps` has length matching `&mut n`.
    let rc = unsafe {
        HidP_GetSpecificValueCaps(HidP_Input, page, 0, usage, caps.as_mut_ptr(), &mut n, pre)
    };
    (rc == 0x0011_0000 && n >= 1)
        .then(|| Range::new(caps[0].LogicalMin, caps[0].LogicalMax, caps[0].BitSize))
}

/// Whether button usage `page`:`usage` exists in a pad's input reports.
pub(in crate::pad) fn has_button_usage(pre: isize, page: u16, usage: u16) -> bool {
    use windows_sys::Win32::Devices::HumanInterfaceDevice::{
        HIDP_BUTTON_CAPS, HIDP_STATUS_BUFFER_TOO_SMALL, HidP_GetSpecificButtonCaps, HidP_Input,
    };
    // SAFETY: `HIDP_BUTTON_CAPS` is a plain C struct where zero-initialization is valid.
    let mut caps: [HIDP_BUTTON_CAPS; 4] = unsafe { std::mem::zeroed() };
    let mut n = caps.len() as u16;
    // SAFETY: `pre` is a live preparsed data handle and `caps` has length matching `&mut n`.
    let rc = unsafe {
        HidP_GetSpecificButtonCaps(HidP_Input, page, 0, usage, caps.as_mut_ptr(), &mut n, pre)
    };
    (rc == 0x0011_0000 && n >= 1) || rc == HIDP_STATUS_BUFFER_TOO_SMALL
}

/// Opens an XInput controller's `&IG_` HID interface purely for slot-to-HID correlation
/// (`correlate_xinput_hid`), never as a standalone `Seat::Device`.
pub(in crate::pad) fn open_ig_hid(
    list: &Arc<Mutex<Vec<IgHid>>>,
    threads: &Arc<Threads>,
    path: String,
) {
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
        // SAFETY: `wide` is null-terminated UTF-16 for an existing HID device interface path.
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
            if ro == INVALID_HANDLE_VALUE {
                return;
            }
            (ro, false)
        }
    };
    // SAFETY: `HIDD_ATTRIBUTES` is a plain C struct where zero-initialization is valid.
    let mut attr: HIDD_ATTRIBUTES = unsafe { std::mem::zeroed() };
    attr.Size = size_of::<HIDD_ATTRIBUTES>() as u32;
    let mut pre = 0isize;
    // SAFETY: `h` is a valid HID handle and `attr.Size` matches `size_of::<HIDD_ATTRIBUTES>()`.
    let got_attr = unsafe { HidD_GetAttributes(h, &mut attr) };
    // SAFETY: `h` is a valid HID handle and `pre` receives an owned preparsed data pointer on success.
    let got_pre = got_attr && unsafe { HidD_GetPreparsedData(h, &mut pre) };
    if !got_attr || !got_pre {
        // SAFETY: `h` is an owned handle opened by `CreateFileW` above.
        unsafe { CloseHandle(h) };
        return;
    }
    // SAFETY: `HIDP_CAPS` is a plain C struct where zero-initialization is valid.
    let mut caps: HIDP_CAPS = unsafe { std::mem::zeroed() };
    // SAFETY: `pre` is a live preparsed data pointer from `HidD_GetPreparsedData`.
    let caps_rc = unsafe { HidP_GetCaps(pre, &mut caps) };
    if caps_rc != HIDP_STATUS_SUCCESS {
        // SAFETY: `pre` and `h` are owned by this function and not yet transferred.
        unsafe {
            HidD_FreePreparsedData(pre);
            CloseHandle(h);
        }
        return;
    }
    if !is_supported_hid_usage(caps.UsagePage, caps.Usage) || caps.InputReportByteLength == 0 {
        // SAFETY: `pre` and `h` are owned by this function and not yet transferred.
        unsafe {
            HidD_FreePreparsedData(pre);
            CloseHandle(h);
        }
        mark_non_gamepad(path);
        return;
    }
    let inst_key =
        peerparty_protocol::input_shm::hid_instance_key(attr.VendorID, attr.ProductID, &path)
            .unwrap_or(0);
    if inst_key == 0 {
        // SAFETY: `pre` and `h` are owned by this function and not yet transferred.
        unsafe {
            HidD_FreePreparsedData(pre);
            CloseHandle(h);
        }
        return;
    }
    let ig_index = ig_index_in_path(&path);
    let product = product_of(h);
    let state = Arc::new(Mutex::new(State::default()));
    let alive = Arc::new(AtomicBool::new(true));
    if !readable {
        // SAFETY: `pre` and `h` are owned by this function and not needed for metadata-only entries.
        unsafe {
            HidD_FreePreparsedData(pre);
            CloseHandle(h);
        }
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
    let home_usages = (
        has_button_usage(pre, 0x01, 0x85),
        has_button_usage(pre, 0x0C, 0x223),
    );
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
        let mut prev_report = Vec::new();
        while !stop.stopping() {
            let mut got = 0u32;
            // SAFETY: `h_raw` is owned by this reader thread and `buf` has at least `len` bytes.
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
            if let Some(report) = buf.get(..got as usize) {
                if prev_report.as_slice() == report {
                    continue;
                }
                prev_report.clear();
                prev_report.extend_from_slice(report);
                if let Some(s) = parse_generic(pre, ranges, home_usages, report) {
                    *reader_state.lock() = s;
                }
            }
        }
        reader_alive.store(false, Ordering::Relaxed);
        // SAFETY: `pre` and `h_raw` ownership transferred to this reader thread and are freed once.
        unsafe {
            HidD_FreePreparsedData(pre);
            CloseHandle(h_raw as _);
        }
    };
    if !threads.spawn("peerparty-ig-hid", read) {
        list.lock().retain(|e| !Arc::ptr_eq(&e.alive, &alive));
        // SAFETY: Reader thread did not start, so `pre` and `h` remain owned here.
        unsafe {
            HidD_FreePreparsedData(pre);
            CloseHandle(h);
        }
    }
}

/// Every HID device's path.
pub(in crate::pad) fn hid_paths() -> Vec<String> {
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
        DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, SP_DEVICE_INTERFACE_DATA,
        SP_DEVICE_INTERFACE_DETAIL_DATA_W, SetupDiDestroyDeviceInfoList,
        SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
    };
    use windows_sys::Win32::Devices::HumanInterfaceDevice::HidD_GetHidGuid;
    // SAFETY: `GUID` is a plain C struct where all-zero bytes are valid.
    let mut guid = unsafe { std::mem::zeroed() };
    // SAFETY: `guid` is a valid mutable `GUID` pointer.
    unsafe { HidD_GetHidGuid(&mut guid) };
    // SAFETY: Querying present HID device interfaces with valid GUID pointer.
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
    let mut buf = [0u32; 256];
    for i in 0.. {
        // SAFETY: `SP_DEVICE_INTERFACE_DATA` is a plain C struct where zero-init is valid.
        let mut iface: SP_DEVICE_INTERFACE_DATA = unsafe { std::mem::zeroed() };
        iface.cbSize = size_of::<SP_DEVICE_INTERFACE_DATA>() as u32;
        // SAFETY: `set` is a live `HDEVINFO` and `iface.cbSize` matches the struct size.
        let enum_ok =
            unsafe { SetupDiEnumDeviceInterfaces(set, std::ptr::null(), &guid, i, &mut iface) };
        if enum_ok == 0 {
            break;
        }
        buf.fill(0);
        let detail = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
        // SAFETY: `buf` is 1024 bytes aligned to 4 bytes, large enough for `SP_DEVICE_INTERFACE_DETAIL_DATA_W`.
        unsafe { (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32 };
        // SAFETY: `detail` points to `buf` whose byte size is passed via `size_of_val`.
        let got_detail = unsafe {
            SetupDiGetDeviceInterfaceDetailW(
                set,
                &iface,
                detail,
                std::mem::size_of_val(&buf) as u32,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if got_detail == 0 {
            continue;
        }
        // SAFETY: `DevicePath` is a null-terminated UTF-16 trailing array within `buf`.
        let p = unsafe { std::ptr::addr_of!((*detail).DevicePath) } as *const u16;
        let mut n = 0;
        // SAFETY: `n` is bounded by 500 `u16` elements (< 1024-byte `buf` minus header) and stops at null.
        while n < 500 && unsafe { *p.add(n) } != 0 {
            n += 1;
        }
        // SAFETY: `p[..n]` lies inside the initialized `buf` returned by `SetupDiGetDeviceInterfaceDetailW`.
        let slice = unsafe { std::slice::from_raw_parts(p, n) };
        paths.push(String::from_utf16_lossy(slice));
    }
    // SAFETY: `set` is an owned `HDEVINFO` handle returned by `SetupDiGetClassDevsW`.
    unsafe { SetupDiDestroyDeviceInfoList(set) };
    paths
}

/// A HID device's product name ("Controller (XBOX 360 For Windows)"), empty when it has
/// none.
pub(in crate::pad) fn product_of(h: windows_sys::Win32::Foundation::HANDLE) -> String {
    let mut buf = [0u16; 128];
    // SAFETY: `h` is a valid HID handle and byte length matches `buf.len() * 2`.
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
    String::from_utf16_lossy(buf.get(..n).unwrap_or(&buf))
        .trim()
        .to_string()
}

/// An XInput controller's USB ids, from `XInputGetCapabilitiesEx` (xinput1_4's ordinal
/// 108, which XInputGetCapabilities lacks them in).
pub(in crate::pad) fn xinput_ids(slot: u32) -> Option<(u16, u16)> {
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    type CapsEx = unsafe extern "system" fn(u32, u32, u32, *mut [u8; 32]) -> u32;
    static CAPS_EX: std::sync::OnceLock<Option<CapsEx>> = std::sync::OnceLock::new();
    let f = (*CAPS_EX.get_or_init(|| {
        let wide: Vec<u16> = "xinput1_4.dll".encode_utf16().chain(Some(0)).collect();
        // SAFETY: `wide` is null-terminated UTF-16 and search is restricted to System32.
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
        // SAFETY: `m` is a loaded `xinput1_4.dll` module; ordinal 108 is `XInputGetCapabilitiesEx`.
        let p = unsafe { GetProcAddress(m, 108 as *const u8) }?;
        // SAFETY: Ordinal 108 in `xinput1_4.dll` matches the `CapsEx` ABI signature.
        Some(unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, CapsEx>(p) })
    }))?;
    // XINPUT_CAPABILITIES_EX (32 bytes): XINPUT_CAPABILITIES (20), VID (2), PID (2), version (2), unk1 (2), unk2 (4).
    let mut caps = [0u8; 32];
    // SAFETY: `f` is the resolved `XInputGetCapabilitiesEx` pointer and `caps` is 32 bytes.
    let rc = unsafe { f(1, slot, 0, &mut caps) };
    (rc == 0).then(|| {
        let vid = u16::from_le_bytes([
            caps.get(20).copied().unwrap_or(0),
            caps.get(21).copied().unwrap_or(0),
        ]);
        let pid = u16::from_le_bytes([
            caps.get(22).copied().unwrap_or(0),
            caps.get(23).copied().unwrap_or(0),
        ]);
        (vid, pid)
    })
}

/// The product name of the XInput-side HID device (`IG_` in its path) with these ids:
/// what Windows calls an XInput controller ("Controller (XBOX 360 For Windows)").
pub(in crate::pad) fn xinput_product(vid: u16, pid: u16) -> Option<String> {
    use windows_sys::Win32::Devices::HumanInterfaceDevice::{HIDD_ATTRIBUTES, HidD_GetAttributes};
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    hid_paths()
        .into_iter()
        .filter(|p| {
            p.as_bytes()
                .windows(3)
                .any(|w| w.eq_ignore_ascii_case(b"ig_"))
        })
        .find_map(|path| {
            let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
            // No access asked: enough for its attributes and strings, and never refused.
            // SAFETY: `wide` is null-terminated UTF-16 and metadata-only open requests no access.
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
            // SAFETY: `HIDD_ATTRIBUTES` is a plain C struct where zero-initialization is valid.
            let mut attr: HIDD_ATTRIBUTES = unsafe { std::mem::zeroed() };
            attr.Size = size_of::<HIDD_ATTRIBUTES>() as u32;
            // SAFETY: `h` is a valid HID handle and `attr.Size` matches `size_of::<HIDD_ATTRIBUTES>()`.
            let got_attr = unsafe { HidD_GetAttributes(h, &mut attr) };
            let ok = got_attr && attr.VendorID == vid && attr.ProductID == pid;
            let name = if ok { product_of(h) } else { String::new() };
            // SAFETY: `h` is an owned handle opened by `CreateFileW` above.
            unsafe { CloseHandle(h) };
            (!name.is_empty()).then_some(name)
        })
}

/// A HID device's serial number, empty when it has none (the game's hook reads the same,
/// `input_shm::hid_key`).
pub(in crate::pad) fn serial_of(h: windows_sys::Win32::Foundation::HANDLE) -> String {
    let mut buf = [0u16; 128];
    // SAFETY: `h` is a valid HID handle and byte length matches `buf.len() * 2`.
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
    String::from_utf16_lossy(buf.get(..n).unwrap_or(&buf))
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
pub(in crate::pad) fn parse_generic(
    pre: isize,
    ranges: Ranges,
    home_usages: (bool, bool),
    report: &[u8],
) -> Option<State> {
    use windows_sys::Win32::Devices::HumanInterfaceDevice::{
        HidP_GetUsageValue, HidP_GetUsages, HidP_Input,
    };
    let mut usages = [0u16; 32];
    let mut n = usages.len() as u32;
    // SAFETY: `pre` is a live preparsed data handle, `usages` matches `&mut n`, and `report` length is passed.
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
    for u in usages.iter().take(n as usize) {
        if let Some((_, b)) = map.iter().find(|(x, _)| x == u) {
            buttons |= b;
        }
    }
    for (present, page, usage) in [
        (home_usages.0, 0x01u16, 0x85u16),
        (home_usages.1, 0x0C, 0x223),
    ] {
        if !present {
            continue;
        }
        let mut other = [0u16; 16];
        let mut m = other.len() as u32;
        // SAFETY: `pre` is a live preparsed data handle, `other` matches `&mut m`, and `report` length is passed.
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
        if rc == 0x0011_0000 && other.get(..m as usize).is_some_and(|s| s.contains(&usage)) {
            buttons |= HOME;
        }
    }
    let value_if = |usage: u16, range: Option<Range>| -> Option<u32> {
        range?;
        let mut v = 0u32;
        // SAFETY: `pre` is a live preparsed data handle and `report` slice bounds match `report.len()`.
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
    if let Some(h) = value_if(0x39, ranges.hat) {
        buttons |= hat_in(h, ranges.hat);
    }
    let pair = |x: u16, rx: Option<Range>, y: u16, ry: Option<Range>| match (
        value_if(x, rx),
        value_if(y, ry),
    ) {
        (Some(vx), Some(vy)) => Some((stick(vx, rx), -stick(vy, ry))),
        _ => None,
    };
    let sim_raw_if = |usage: u16, range: Option<Range>| -> Option<u32> {
        range?;
        let mut v = 0u32;
        // SAFETY: `pre` is a live preparsed data handle and `report` slice bounds match `report.len()`.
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
    let mut lx = value_if(0x30, ranges.x)
        .map(|v| stick(v, ranges.x))
        .unwrap_or(0.0);
    let ly = value_if(0x31, ranges.y)
        .map(|v| -stick(v, ranges.y))
        .unwrap_or(0.0);
    if ranges.x.is_none()
        && let Some(sv) = sim_raw_if(0xC8, ranges.steering)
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
    let sim = |usage: u16, r: Option<Range>| -> Option<f32> {
        sim_raw_if(usage, r).map(|v| pulled_by(v, r))
    };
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
            value_if(0x32, ranges.z).map_or(0.0, |v| pulled_by(v, ranges.z)),
            value_if(0x35, ranges.rz).map_or(0.0, |v| pulled_by(v, ranges.rz)),
        )
    } else if rxry && ranges.z.is_some() {
        value_if(0x32, ranges.z).map_or((0.0, 0.0), |v| shared_triggers(stick(v, ranges.z)))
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
