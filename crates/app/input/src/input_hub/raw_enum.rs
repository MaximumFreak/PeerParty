use peerparty_base::sync::Mutex;
use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use peerparty_protocol::input_shm::kbm_device_key;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Input::{
    GetRawInputDeviceInfoW, GetRawInputDeviceList, RAWINPUTDEVICELIST, RIDI_DEVICENAME,
};

use super::raw_win::{
    DEVICE_CACHE_GEN, HOTPLUG_ACTIVE, RAW_HWND, RIM_TYPEKEYBOARD, RIM_TYPEMOUSE, is_hotplug_active,
    proc,
};
use super::{KbmDeviceInfo, KbmKind, direct::populate_device_activities};

/// Resolves a Raw Input `HANDLE` to its device interface path (`RIDI_DEVICENAME`).
pub(crate) fn device_path_of(hdev: isize) -> Option<String> {
    if hdev == 0 {
        return None;
    }
    let mut len = 0u32;
    // SAFETY: Querying required buffer size with a null output pointer and valid `&mut len`.
    unsafe {
        GetRawInputDeviceInfoW(hdev as _, RIDI_DEVICENAME, std::ptr::null_mut(), &mut len);
    }
    if len == 0 || len > 1024 {
        return None;
    }
    let mut buf = vec![0u16; len as usize + 1];
    // SAFETY: `buf` is allocated with at least `len` `u16` elements matching `&mut len`.
    let got = unsafe {
        GetRawInputDeviceInfoW(
            hdev as _,
            RIDI_DEVICENAME,
            buf.as_mut_ptr().cast(),
            &mut len,
        )
    };
    if got == u32::MAX || got == 0 {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(got as usize);
    let s = String::from_utf16_lossy(buf.get(..end).unwrap_or(&[]));
    (!s.trim().is_empty()).then_some(s)
}

/// Combines HID manufacturer and product strings into a clean display name without
/// duplicating the brand when the product string already includes it.
pub(crate) fn combine_hid_name(mfg: &str, prod: &str, kind: KbmKind) -> Option<String> {
    let mfg = mfg.trim();
    let prod = prod.trim();
    match (mfg.is_empty(), prod.is_empty()) {
        (false, false) => {
            let prod_low = prod.to_lowercase();
            let mfg_low = mfg.to_lowercase();
            let brand_word = mfg_low
                .split_whitespace()
                .next()
                .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()))
                .unwrap_or("");
            if prod_low.contains(&mfg_low)
                || (brand_word.len() >= 3 && prod_low.contains(brand_word))
            {
                Some(prod.to_string())
            } else {
                Some(format!("{mfg} {prod}"))
            }
        }
        (true, false) => Some(prod.to_string()),
        (false, true) => Some(match kind {
            KbmKind::Keyboard => format!("{mfg} Keyboard"),
            KbmKind::Mouse => format!("{mfg} Mouse"),
        }),
        (true, true) => None,
    }
}

fn fallback_kbm_name(kind: KbmKind, ordinal: usize) -> String {
    match kind {
        KbmKind::Keyboard => format!("Keyboard #{ordinal}"),
        KbmKind::Mouse => format!("Mouse #{ordinal}"),
    }
}

/// Caches `(resolved_hid_name, badge)` by Raw Input device interface path so refreshes
/// never re-issue synchronous `CreateFileW` / `HidD_Get*String` USB control transfers
/// for already-probed keyboards and mice.
type HidNameCache = Mutex<HashMap<String, (Option<String>, String)>>;

fn hid_name_cache() -> &'static HidNameCache {
    static CACHE: OnceLock<HidNameCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn contains_ci(hay: &str, needle: &[u8]) -> bool {
    hay.as_bytes()
        .windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle))
}

/// Reads friendly HID manufacturer + product name from a device interface path (no read access needed).
pub(crate) fn friendly_kbm_name(path: &str, kind: KbmKind, ordinal: usize) -> (String, String) {
    if let Some((cached_name, badge)) = hid_name_cache().lock().get(path).cloned() {
        let label = cached_name.unwrap_or_else(|| fallback_kbm_name(kind, ordinal));
        return (label, badge);
    }
    let badge =
        if contains_ci(path, b"acpi") || contains_ci(path, b"i8042") || contains_ci(path, b"ps2") {
            "PS/2"
        } else if contains_ci(path, b"bth")
            || contains_ci(path, b"00001124")
            || contains_ci(path, b"00001812")
        {
            "Bluetooth"
        } else if contains_ci(path, b"hid#") {
            "USB"
        } else {
            "HID"
        }
        .to_string();
    let mut resolved = None;
    if contains_ci(path, b"hid#") {
        use windows_sys::Win32::Devices::HumanInterfaceDevice::{
            HidD_GetManufacturerString, HidD_GetProductString,
        };
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::Storage::FileSystem::{
            CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        };
        let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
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
        if h != INVALID_HANDLE_VALUE {
            let mut mfg_buf = [0u16; 128];
            let mut prod_buf = [0u16; 128];
            // SAFETY: `h` is a valid HID handle and `mfg_buf` byte size matches `mfg_buf.len() * 2`.
            let mfg_ok = unsafe {
                HidD_GetManufacturerString(
                    h,
                    mfg_buf.as_mut_ptr().cast(),
                    (mfg_buf.len() * 2) as u32,
                )
            };
            // SAFETY: `h` is a valid HID handle and `prod_buf` byte size matches `prod_buf.len() * 2`.
            let prod_ok = unsafe {
                HidD_GetProductString(h, prod_buf.as_mut_ptr().cast(), (prod_buf.len() * 2) as u32)
            };
            // SAFETY: `h` is an owned handle opened by `CreateFileW` above.
            unsafe { CloseHandle(h) };
            let mfg = if mfg_ok {
                let n = mfg_buf
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(mfg_buf.len());
                String::from_utf16_lossy(mfg_buf.get(..n).unwrap_or(&[]))
            } else {
                String::new()
            };
            let prod = if prod_ok {
                let n = prod_buf
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(prod_buf.len());
                String::from_utf16_lossy(prod_buf.get(..n).unwrap_or(&[]))
            } else {
                String::new()
            };
            resolved = combine_hid_name(&mfg, &prod, kind);
        }
    }
    {
        let mut cache = hid_name_cache().lock();
        if cache.len() >= 256 {
            cache.clear();
        }
        cache.insert(path.to_string(), (resolved.clone(), badge.clone()));
    }
    let label = resolved.unwrap_or_else(|| fallback_kbm_name(kind, ordinal));
    (label, badge)
}

/// Filters out software/virtual KBM drivers (root-enumerated `ROOT\...`, software `SWD\...`,
/// RDP / Terminal Services, and virtual HID drivers) so only real hardware appears in Input Stage.
pub(crate) fn is_virtual_ghost(path: &str) -> bool {
    let body = path
        .strip_prefix(r"\\?\")
        .or_else(|| path.strip_prefix(r"\??\"))
        .unwrap_or(path);
    if body
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("root#") || p.eq_ignore_ascii_case("root\\"))
        || body
            .get(..4)
            .is_some_and(|p| p.eq_ignore_ascii_case("swd#") || p.eq_ignore_ascii_case("swd\\"))
    {
        return true;
    }
    contains_ci(path, b"rdp_kbd")
        || contains_ci(path, b"rdp_mou")
        || contains_ci(path, b"ts_mouse")
        || contains_ci(path, b"ts_kbd")
        || contains_ci(path, b"virtual_keyboard")
        || contains_ci(path, b"virtual_mouse")
        || contains_ci(path, b"virtualkeyboard")
        || contains_ci(path, b"virtualmouse")
        || contains_ci(path, b"vmulti")
}

/// Enumerates all physical keyboards and mice (static hardware descriptors only).
fn enumerate_devices_static() -> Vec<KbmDeviceInfo> {
    let mut n = 0u32;
    // SAFETY: Querying required device count with a null buffer and valid `&mut n`.
    let rc = unsafe {
        GetRawInputDeviceList(
            std::ptr::null_mut(),
            &mut n,
            size_of::<RAWINPUTDEVICELIST>() as u32,
        )
    };
    if rc == u32::MAX || n == 0 {
        return Vec::new();
    }
    // SAFETY: `RAWINPUTDEVICELIST` is a plain C struct where all-zero bytes are valid.
    let zero: RAWINPUTDEVICELIST = unsafe { std::mem::zeroed() };
    let mut list: Vec<RAWINPUTDEVICELIST> = vec![zero; n as usize + 8];
    let mut cap = list.len() as u32;
    // SAFETY: `list` has `cap` elements of size `size_of::<RAWINPUTDEVICELIST>()`.
    let got = unsafe {
        GetRawInputDeviceList(
            list.as_mut_ptr(),
            &mut cap,
            size_of::<RAWINPUTDEVICELIST>() as u32,
        )
    };
    if got == u32::MAX {
        return Vec::new();
    }
    list.truncate(got as usize);
    let mut out = Vec::new();
    let mut seen_keys = std::collections::HashSet::new();
    let (mut kb_ord, mut ms_ord) = (0usize, 0usize);
    for d in list {
        let kind = match d.dwType {
            RIM_TYPEKEYBOARD => KbmKind::Keyboard,
            RIM_TYPEMOUSE => KbmKind::Mouse,
            _ => continue,
        };
        let Some(path) = device_path_of(d.hDevice as isize) else {
            continue;
        };
        if is_virtual_ghost(&path) {
            continue;
        }
        let key = kbm_device_key(&path);
        if key == 0 || !seen_keys.insert(key) {
            continue;
        }
        let ord = match kind {
            KbmKind::Keyboard => {
                kb_ord += 1;
                kb_ord
            }
            KbmKind::Mouse => {
                ms_ord += 1;
                ms_ord
            }
        };
        let (label, badge) = friendly_kbm_name(&path, kind, ord);
        let token = match kind {
            KbmKind::Keyboard => format!("kb:{key:016x}"),
            KbmKind::Mouse => format!("mouse:{key:016x}"),
        };
        out.push(KbmDeviceInfo {
            key,
            token,
            kind,
            label,
            badge,
            active: false,
            last_activity: String::new(),
        });
    }
    // Disambiguate identical product names ("Logitech G502" -> "Logitech G502 #1", "#2").
    let mut counts: HashMap<(KbmKind, String), usize> = HashMap::new();
    for d in &out {
        *counts.entry((d.kind, d.label.clone())).or_insert(0) += 1;
    }
    let mut seen_idx: HashMap<(KbmKind, String), usize> = HashMap::new();
    for d in &mut out {
        if counts.get(&(d.kind, d.label.clone())).copied().unwrap_or(0) > 1 {
            let idx = seen_idx.entry((d.kind, d.label.clone())).or_insert(0);
            *idx += 1;
            d.label = format!("{} #{}", d.label, *idx);
        }
    }
    out
}

#[derive(Default)]
struct KbmListCache {
    entries: Vec<KbmDeviceInfo>,
    cached_gen: u64,
    updated_at: Option<Instant>,
    in_flight: bool,
    wake: Option<Box<dyn FnOnce() + Send>>,
}

/// Enumerates all physical keyboards and mice with friendly names & Touch-to-Identify status
/// without blocking the caller: returns the cached snapshot immediately and refreshes static
/// HID descriptors on a background thread when uninitialized, stale, or after a HID hotplug
/// event, invoking `wake` once fresh data is stored.
pub(crate) fn list_devices_with_wake(wake: Option<Box<dyn FnOnce() + Send>>) -> Vec<KbmDeviceInfo> {
    static CACHE: OnceLock<Mutex<KbmListCache>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(KbmListCache::default()));
    let cur_gen = DEVICE_CACHE_GEN.load(Ordering::Acquire);
    let ttl = if is_hotplug_active() {
        Duration::from_secs(30)
    } else {
        Duration::from_secs(5)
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
                    let gen_before = DEVICE_CACHE_GEN.load(Ordering::Acquire);
                    let fresh = enumerate_devices_static();
                    let gen_after = DEVICE_CACHE_GEN.load(Ordering::Acquire);
                    let (done, wake_cb) = {
                        let mut guard = cache.lock();
                        let changed = guard.entries != fresh || guard.updated_at.is_none();
                        any_changed |= changed;
                        guard.entries = fresh;
                        guard.cached_gen = gen_before;
                        guard.updated_at = Some(Instant::now());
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
                    // Brief settle delay to coalesce multi-interface USB arrival bursts.
                    std::thread::sleep(Duration::from_millis(50));
                }
            })
            .is_err()
    {
        let mut guard = cache.lock();
        guard.in_flight = false;
        guard.wake = None;
    }
    populate_device_activities(&mut out);
    out
}

pub(crate) fn list_devices() -> Vec<KbmDeviceInfo> {
    list_devices_with_wake(None)
}

/// Runs the dedicated Windows Raw Input message loop owning the `HWND_MESSAGE` window.
/// Starts at normal thread priority for launcher UI Touch-to-Identify and dynamically
/// elevates to `THREAD_PRIORITY_HIGHEST` while a split-screen session is active.
pub(super) fn run_raw_input_loop() {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Input::{
        RAWINPUTDEVICE, RIDEV_INPUTSINK, RIDEV_REMOVE, RegisterRawInputDevices,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, GetMessageW, HWND_MESSAGE, MSG,
        RegisterClassW, WNDCLASSW,
    };
    const DBT_DEVTYP_DEVICEINTERFACE: u32 = 5;
    const DEVICE_NOTIFY_WINDOW_HANDLE: u32 = 0x0000_0000;
    // GUID_DEVINTERFACE_HID = {4D1E55B2-F16F-11CF-88CB-001111000030}: only subscribe to
    // HID interface arrival/removal so unrelated audio/BT/storage events don't trigger
    // constant KBM and gamepad rescans.
    const GUID_DEVINTERFACE_HID: [u8; 16] = [
        0xB2, 0x55, 0x1E, 0x4D, 0x6F, 0xF1, 0xCF, 0x11, 0x88, 0xCB, 0x00, 0x11, 0x11, 0x00, 0x00,
        0x30,
    ];
    #[repr(C)]
    struct DevBroadcastDeviceInterfaceW {
        dbcc_size: u32,
        dbcc_devicetype: u32,
        dbcc_reserved: u32,
        dbcc_classguid: [u8; 16],
        dbcc_name: [u16; 1],
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn RegisterDeviceNotificationW(
            hrecipient: HWND,
            notificationfilter: *const std::ffi::c_void,
            flags: u32,
        ) -> *mut std::ffi::c_void;
        fn UnregisterDeviceNotification(handle: *mut std::ffi::c_void) -> i32;
    }
    static CLASS: std::sync::Once = std::sync::Once::new();
    let class: Vec<u16> = "peerparty-rawinput".encode_utf16().chain(Some(0)).collect();
    // SAFETY: Null module handle queries the current executable's HMODULE.
    let module = unsafe { GetModuleHandleW(std::ptr::null()) };
    CLASS.call_once(|| {
        // SAFETY: `WNDCLASSW` is a plain C struct where zero-initialization is valid.
        let mut wc: WNDCLASSW = unsafe { std::mem::zeroed() };
        wc.lpfnWndProc = Some(proc);
        wc.hInstance = module;
        wc.lpszClassName = class.as_ptr();
        // SAFETY: `wc` is fully initialized and `class` outlives `RegisterClassW`.
        unsafe { RegisterClassW(&wc) };
    });
    // SAFETY: `class` is a registered null-terminated class name for a message-only window.
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            class.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            std::ptr::null_mut(),
            module,
            std::ptr::null(),
        )
    };
    if hwnd.is_null() {
        return;
    }
    let devices = [2u16, 6].map(|usage| RAWINPUTDEVICE {
        usUsagePage: 1,
        usUsage: usage,
        dwFlags: RIDEV_INPUTSINK,
        hwndTarget: hwnd,
    });
    // SAFETY: `devices` points to valid `RAWINPUTDEVICE` entries targeting live `hwnd`.
    let registered = unsafe {
        RegisterRawInputDevices(
            devices.as_ptr(),
            devices.len() as u32,
            size_of::<RAWINPUTDEVICE>() as u32,
        )
    };
    if registered == 0 {
        // SAFETY: `hwnd` was created on this thread by `CreateWindowExW` and is unused.
        unsafe { DestroyWindow(hwnd) };
        return;
    }
    let filter = DevBroadcastDeviceInterfaceW {
        dbcc_size: size_of::<DevBroadcastDeviceInterfaceW>() as u32,
        dbcc_devicetype: DBT_DEVTYP_DEVICEINTERFACE,
        dbcc_reserved: 0,
        dbcc_classguid: GUID_DEVINTERFACE_HID,
        dbcc_name: [0u16; 1],
    };
    // SAFETY: `hwnd` is valid and `filter` matches `DEV_BROADCAST_DEVICEINTERFACE_W`.
    let dev_notify = unsafe {
        RegisterDeviceNotificationW(
            hwnd,
            (&filter as *const DevBroadcastDeviceInterfaceW).cast(),
            DEVICE_NOTIFY_WINDOW_HANDLE,
        )
    };
    if !dev_notify.is_null() {
        HOTPLUG_ACTIVE.store(true, Ordering::Release);
    }
    RAW_HWND.store(hwnd as usize, Ordering::Release);
    // SAFETY: `MSG` is a plain C struct where all-zero bytes are valid.
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    loop {
        // SAFETY: `msg` is a valid mutable `MSG` buffer on this thread's message loop.
        let gm = unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) };
        if gm <= 0 {
            break;
        }
        // SAFETY: `msg` was just populated by `GetMessageW`.
        unsafe { DispatchMessageW(&msg) };
    }
    RAW_HWND.store(0, Ordering::Release);
    HOTPLUG_ACTIVE.store(false, Ordering::Release);
    if !dev_notify.is_null() {
        // SAFETY: `dev_notify` is a live handle returned by `RegisterDeviceNotificationW`.
        unsafe { UnregisterDeviceNotification(dev_notify) };
    }
    let remove = [2u16, 6].map(|usage| RAWINPUTDEVICE {
        usUsagePage: 1,
        usUsage: usage,
        dwFlags: RIDEV_REMOVE,
        hwndTarget: std::ptr::null_mut(),
    });
    // SAFETY: `remove` is valid and `hwnd` is owned by this thread and torn down last.
    unsafe {
        RegisterRawInputDevices(
            remove.as_ptr(),
            remove.len() as u32,
            size_of::<RAWINPUTDEVICE>() as u32,
        );
        DestroyWindow(hwnd);
    }
}
