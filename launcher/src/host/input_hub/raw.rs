#[cfg(windows)]
use super::*;
#[cfg(windows)]
#[allow(unused_imports)]
pub(super) use raw_win::*;

/// Dedicated high-priority (`THREAD_PRIORITY_HIGHEST`) Windows Raw Input engine:
/// reads every physical keyboard and mouse by persistent `kbm_device_key`, updates
/// lock-free `FastKeyboardBlock` / `FastMouseBlock` directly inside `WM_INPUT` (zero
/// host-tick wait), posts keyboard/mouse messages directly to pinned target HWNDs,
/// and tracks live Touch-to-Identify pulses for the Input Stage UI.
#[cfg(windows)]
pub struct RawInput {
    pub(super) thread_id: u32,
    pub(super) join: Option<std::thread::JoinHandle<()>>,
}

#[cfg(windows)]
pub(crate) mod raw_win {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
    use std::sync::{Arc, OnceLock};
    use peerparty_core::sync::Mutex;
    use std::time::Instant;

    use peerparty_protocol::input_shm::{
        MOUSE_LEFT, MOUSE_MIDDLE, MOUSE_RIGHT, MOUSE_X1, MOUSE_X2, kbm_device_key,
    };
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
    // Wake events are signaled via `gpu::WakeHandle::signal`.
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetKeyboardLayout, MapVirtualKeyW, ToUnicodeEx};
    use windows_sys::Win32::UI::Input::{
        GetRawInputData, GetRawInputDeviceInfoW, GetRawInputDeviceList, HRAWINPUT, RAWINPUT, RAWINPUTDEVICELIST,
        RAWINPUTHEADER, RID_INPUT, RIDI_DEVICENAME,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DefWindowProcW, PostMessageW, WM_CHAR, WM_DEVICECHANGE, WM_INPUT, WM_KEYDOWN, WM_KEYUP,
        WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
        WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_XBUTTONDOWN, WM_XBUTTONUP,
    };

    use super::{DirectRouting, KbmDeviceInfo, KbmKind, RawEvent};

    /// Set on any `WM_DEVICECHANGE` so `Pads` retries disconnected XInput slots immediately
    /// instead of waiting out the 2-second backoff, and caches refresh.
    pub(crate) static DEVICE_CHANGED: AtomicBool = AtomicBool::new(false);
    static DEVICE_CACHE_GEN: AtomicU64 = AtomicU64::new(1);

    /// Shared RCU routing table updated by `SessionHost`, read lock-free on the Raw Input
    /// thread via version-checked thread-local cache.
    static ROUTING_VER: AtomicU64 = AtomicU64::new(0);
    static ROUTING: OnceLock<Mutex<Arc<DirectRouting>>> = OnceLock::new();
    /// Pending per-keyboard overlay open request (`instance_idx + 1`, `0` = none).
    static OVERLAY_REQ: AtomicU32 = AtomicU32::new(0);

    pub(crate) fn routing_store() -> &'static Mutex<Arc<DirectRouting>> {
        ROUTING.get_or_init(|| Mutex::new(Arc::new(DirectRouting::default())))
    }

    pub(crate) fn set_routing(r: DirectRouting) {
        *routing_store().lock() = Arc::new(r);
        ROUTING_VER.fetch_add(1, Ordering::Release);
    }

    pub(crate) fn take_overlay_instance() -> Option<usize> {
        let v = OVERLAY_REQ.swap(0, Ordering::AcqRel);
        v.checked_sub(1).map(|i| i as usize)
    }

    /// Live per-device Touch-to-Identify activity timestamps & short labels.
    struct ActivityMap {
        entries: HashMap<u64, (u64, String)>,
    }

    fn activity_store() -> &'static Mutex<ActivityMap> {
        static ACT: OnceLock<Mutex<ActivityMap>> = OnceLock::new();
        ACT.get_or_init(|| Mutex::new(ActivityMap { entries: HashMap::new() }))
    }

    pub(crate) fn mono_ms() -> u64 {
        static START: OnceLock<Instant> = OnceLock::new();
        START.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
    }

    pub(crate) fn note_activity(key: u64, label: &str) {
        if key == 0 {
            return;
        }
        let now = mono_ms();
        // Throttle high-rate mouse motion ("Moving" at 1000-8000 Hz) to ~30 Hz per thread
        // and reuse existing String allocations in-place (zero allocs on mouse movement).
        if label == "Moving" {
            thread_local! {
                static LAST_MOVE: std::cell::Cell<(u64, u64)> = const { std::cell::Cell::new((0, 0)) };
            }
            let (prev_key, prev_ms) = LAST_MOVE.get();
            if prev_key == key && now.saturating_sub(prev_ms) < 32 {
                return;
            }
            LAST_MOVE.set((key, now));
        }
        if let Some(mut map) = activity_store().try_lock() {
            if let Some(entry) = map.entries.get_mut(&key) {
                entry.0 = now;
                if entry.1 != label {
                    entry.1.clear();
                    entry.1.push_str(label);
                }
                return;
            }
            if map.entries.len() > 64 {
                map.entries.retain(|_, (t, _)| now.saturating_sub(*t) < 5_000);
            }
            map.entries.insert(key, (now, label.to_string()));
        }
    }

    pub(crate) fn vk_short_label(vk: u8) -> String {
        match vk {
            0x30..=0x39 | 0x41..=0x5A => (vk as char).to_string(),
            0x20 => "Space".into(),
            0x0D => "Enter".into(),
            0x1B => "Esc".into(),
            0x09 => "Tab".into(),
            0x08 => "Bksp".into(),
            0x25 => "Left".into(),
            0x26 => "Up".into(),
            0x27 => "Right".into(),
            0x28 => "Down".into(),
            0xA0 | 0xA1 | 0x10 => "Shift".into(),
            0xA2 | 0xA3 | 0x11 => "Ctrl".into(),
            0xA4 | 0xA5 | 0x12 => "Alt".into(),
            0x70..=0x7B => format!("F{}", vk - 0x6F),
            _ => format!("Key {vk:#04X}"),
        }
    }

    const RIM_TYPEMOUSE: u32 = 0;
    const RIM_TYPEKEYBOARD: u32 = 1;
    const RI_KEY_BREAK: u16 = 1;
    const RI_KEY_E0: u16 = 2;
    const MOUSE_MOVE_ABSOLUTE: u16 = 1;
    const RI_MOUSE_WHEEL: u16 = 0x0400;
    /// `RI_MOUSE_*` down and up bits, each with its `MOUSE_*` button.
    const BUTTONS: [(u16, u16, u32); 5] = [
        (0x0001, 0x0002, MOUSE_LEFT),
        (0x0004, 0x0008, MOUSE_RIGHT),
        (0x0010, 0x0020, MOUSE_MIDDLE),
        (0x0040, 0x0080, MOUSE_X1),
        (0x0100, 0x0200, MOUSE_X2),
    ];

    /// Resolves a Raw Input `HANDLE` to its device interface path (`RIDI_DEVICENAME`).
    pub(crate) fn device_path_of(hdev: isize) -> Option<String> {
        if hdev == 0 {
            return None;
        }
        let mut len = 0u32;
        unsafe { GetRawInputDeviceInfoW(hdev as _, RIDI_DEVICENAME, std::ptr::null_mut(), &mut len) };
        if len == 0 || len > 1024 {
            return None;
        }
        let mut buf = vec![0u16; len as usize + 1];
        let got = unsafe { GetRawInputDeviceInfoW(hdev as _, RIDI_DEVICENAME, buf.as_mut_ptr().cast(), &mut len) };
        if got == u32::MAX || got == 0 {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(got as usize);
        let s = String::from_utf16_lossy(&buf[..end]);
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
                if prod_low.contains(&mfg_low) || (brand_word.len() >= 3 && prod_low.contains(brand_word)) {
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

    /// Reads friendly HID manufacturer + product name from a device interface path (no read access needed).
    pub(crate) fn friendly_kbm_name(path: &str, kind: KbmKind, ordinal: usize) -> (String, String) {
        let lower = path.to_ascii_lowercase();
        let badge = if lower.contains("acpi") || lower.contains("i8042") || lower.contains("ps2") {
            "PS/2"
        } else if lower.contains("bth") || lower.contains("00001124") || lower.contains("00001812") {
            "Bluetooth"
        } else if lower.contains("hid#") {
            "USB"
        } else {
            "HID"
        }
        .to_string();
        if lower.contains("hid#") {
            use windows_sys::Win32::Devices::HumanInterfaceDevice::{HidD_GetManufacturerString, HidD_GetProductString};
            use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
            use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
            let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
            let h = unsafe { CreateFileW(wide.as_ptr(), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, std::ptr::null(), OPEN_EXISTING, 0, std::ptr::null_mut()) };
            if h != INVALID_HANDLE_VALUE {
                let mut mfg_buf = [0u16; 128];
                let mut prod_buf = [0u16; 128];
                let mfg_ok = unsafe { HidD_GetManufacturerString(h, mfg_buf.as_mut_ptr().cast(), (mfg_buf.len() * 2) as u32) };
                let prod_ok = unsafe { HidD_GetProductString(h, prod_buf.as_mut_ptr().cast(), (prod_buf.len() * 2) as u32) };
                unsafe { CloseHandle(h) };
                let mfg = if mfg_ok {
                    let n = mfg_buf.iter().position(|&c| c == 0).unwrap_or(mfg_buf.len());
                    String::from_utf16_lossy(&mfg_buf[..n])
                } else {
                    String::new()
                };
                let prod = if prod_ok {
                    let n = prod_buf.iter().position(|&c| c == 0).unwrap_or(prod_buf.len());
                    String::from_utf16_lossy(&prod_buf[..n])
                } else {
                    String::new()
                };
                if let Some(name) = combine_hid_name(&mfg, &prod, kind) {
                    return (name, badge);
                }
            }
        }
        let fallback = match kind {
            KbmKind::Keyboard => format!("Keyboard #{ordinal}"),
            KbmKind::Mouse => format!("Mouse #{ordinal}"),
        };
        (fallback, badge)
    }

    /// Filters out software/virtual KBM drivers (root-enumerated `ROOT\...`, software `SWD\...`,
    /// RDP / Terminal Services, and virtual HID drivers) so only real hardware appears in Input Stage.
    pub(crate) fn is_virtual_ghost(path: &str) -> bool {
        let l = path.to_ascii_lowercase();
        let body = l.strip_prefix(r"\\?\").or_else(|| l.strip_prefix(r"\??\")).unwrap_or(&l);
        if body.starts_with("root#") || body.starts_with("root\\") || body.starts_with("swd#") || body.starts_with("swd\\") {
            return true;
        }
        l.contains("rdp_kbd")
            || l.contains("rdp_mou")
            || l.contains("ts_mouse")
            || l.contains("ts_kbd")
            || l.contains("virtual_keyboard")
            || l.contains("virtual_mouse")
            || l.contains("virtualkeyboard")
            || l.contains("virtualmouse")
            || l.contains("vmulti")
    }

    /// Enumerates all physical keyboards and mice (static hardware descriptors only).
    fn enumerate_devices_static() -> Vec<KbmDeviceInfo> {
        let mut n = 0u32;
        if unsafe { GetRawInputDeviceList(std::ptr::null_mut(), &mut n, size_of::<RAWINPUTDEVICELIST>() as u32) } == u32::MAX || n == 0 {
            return Vec::new();
        }
        let mut list: Vec<RAWINPUTDEVICELIST> = vec![unsafe { std::mem::zeroed() }; n as usize + 8];
        let mut cap = list.len() as u32;
        let got = unsafe { GetRawInputDeviceList(list.as_mut_ptr(), &mut cap, size_of::<RAWINPUTDEVICELIST>() as u32) };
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
            let Some(path) = device_path_of(d.hDevice as isize) else { continue };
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
            out.push(KbmDeviceInfo { key, token, kind, label, badge, active: false, last_activity: String::new() });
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

    /// Enumerates all physical keyboards and mice with friendly names & Touch-to-Identify status.
    /// Static device descriptors are cached until `WM_DEVICECHANGE` (with a 2 s fallback TTL)
    /// so UI frames never block on synchronous `CreateFileW` / `HidD_Get*String` queries.
    pub(crate) fn list_devices() -> Vec<KbmDeviceInfo> {
        static CACHE: OnceLock<Mutex<Option<(u64, Instant, Vec<KbmDeviceInfo>)>>> = OnceLock::new();
        let cache = CACHE.get_or_init(|| Mutex::new(None));
        let cur_gen = DEVICE_CACHE_GEN.load(Ordering::Acquire);
        let mut out = {
            let guard = cache.lock();
            if let Some((cached_gen, at, entries)) = guard.as_ref()
                && *cached_gen == cur_gen
                && at.elapsed() < std::time::Duration::from_secs(2)
            {
                Some(entries.clone())
            } else {
                None
            }
        }
        .unwrap_or_else(|| {
            let fresh = enumerate_devices_static();
            *cache.lock() = Some((cur_gen, Instant::now(), fresh.clone()));
            fresh
        });
        let now = mono_ms();
        let act = activity_store().lock();
        for d in &mut out {
            if let Some((t, lbl)) = act.entries.get(&d.key)
                && now.saturating_sub(*t) < 700
            {
                d.active = true;
                d.last_activity = lbl.clone();
            }
        }
        out
    }

    /// Ensures a lightweight global Raw Input listener is running for launcher UI
    /// Touch-to-Identify even before a split-screen session starts.
    pub(crate) fn ensure_global_monitor() {
        static GLOBAL: OnceLock<Option<super::RawInput>> = OnceLock::new();
        let _ = GLOBAL.get_or_init(super::RawInput::start);
    }

    /// Per-thread state on the dedicated `peerparty-rawinput` thread (zero locks on hot path!).
    pub(crate) struct ThreadState {
        dev_gen: u64,
        /// `hDevice -> stable kbm_device_key`
        dev_keys: HashMap<isize, u64>,
        routing_ver: u64,
        pub(crate) routing: Arc<DirectRouting>,
        /// Per-pinned-keyboard Win32 256-byte key state for independent `ToUnicodeEx`.
        kb_states: HashMap<u64, [u8; 256]>,
        /// Per-pinned-mouse virtual cursor coordinates `(cx, cy)` & coalesced move seq.
        mouse_pos: HashMap<u64, (i32, i32)>,
        mouse_move_posted: HashMap<u64, (u32, Instant)>,
    }

    impl Default for ThreadState {
        fn default() -> Self {
            Self {
                dev_gen: 0,
                dev_keys: HashMap::new(),
                routing_ver: 0,
                routing: Arc::new(DirectRouting::default()),
                kb_states: HashMap::new(),
                mouse_pos: HashMap::new(),
                mouse_move_posted: HashMap::new(),
            }
        }
    }

    thread_local! {
        static TLS: RefCell<ThreadState> = RefCell::new(ThreadState::default());
    }

    /// A keyboard's raw report as a key: Shift, Ctrl and Alt as the side they are
    /// (VK_LSHIFT ... VK_RMENU: raw input says only VK_SHIFT, the scan code or the E0
    /// prefix tells the side). None for the 0xFF Windows sends for a key that is part
    /// of another (an escape sequence's first half).
    pub(crate) fn key_event(device: u64, vkey: u16, make: u16, flags: u16) -> Option<RawEvent> {
        let e0 = flags & RI_KEY_E0 != 0;
        let vk = match vkey {
            0x10 => if make == 0x36 { 0xA1 } else { 0xA0 },
            0x11 => if e0 { 0xA3 } else { 0xA2 },
            0x12 => if e0 { 0xA5 } else { 0xA4 },
            0xFF => return None,
            v => u8::try_from(v).ok()?,
        };
        Some(RawEvent::Key { device, vk, down: flags & RI_KEY_BREAK == 0 })
    }

    /// The events in a mouse's raw report: its button changes, wheel and motion.
    pub(crate) fn mouse_events(device: u64, flags: u16, button_flags: u16, button_data: u16, dx: i32, dy: i32) -> Vec<RawEvent> {
        let mut out = Vec::new();
        let (down, up) = BUTTONS.iter().fold((0, 0), |(d, u), (bd, bu, b)| (d | if button_flags & bd != 0 { *b } else { 0 }, u | if button_flags & bu != 0 { *b } else { 0 }));
        if down | up != 0 {
            out.push(RawEvent::Buttons { device, down, up });
        }
        if button_flags & RI_MOUSE_WHEEL != 0 {
            out.push(RawEvent::Wheel { device, delta: i32::from(button_data as i16) });
        }
        // A tablet's absolute positions aren't motion.
        if flags & MOUSE_MOVE_ABSOLUTE == 0 && (dx != 0 || dy != 0) {
            out.push(RawEvent::Motion { device, dx, dy });
        }
        out
    }

    pub(crate) fn resolve_key(st: &mut ThreadState, hdev: isize) -> u64 {
        let cur_gen = DEVICE_CACHE_GEN.load(Ordering::Acquire);
        if st.dev_gen != cur_gen {
            st.dev_gen = cur_gen;
            st.dev_keys.clear();
        }
        if let Some(&k) = st.dev_keys.get(&hdev) {
            return k;
        }
        let key = device_path_of(hdev).map_or(0, |p| kbm_device_key(&p));
        let key = if key != 0 { key } else { hdev as usize as u64 };
        if st.dev_keys.len() >= 64 {
            st.dev_keys.clear();
        }
        st.dev_keys.insert(hdev, key);
        key
    }

    pub(crate) fn release_held_keys(st: &mut ThreadState, device: u64, target: &super::DirectKbTarget) {
        let Some(state) = st.kb_states.get_mut(&device) else { return };
        if let Some(fk) = target.mapping.fast_keyboard() {
            fk.clear_keys();
        }
        let hwnd = target.hwnd as HWND;
        let is_alt = state[0x12] != 0;
        if !hwnd.is_null() {
            for vk in 1u8..=254 {
                if state[vk as usize] != 0 {
                    let has_sided = match vk {
                        0x10 => state[0xA0] != 0 || state[0xA1] != 0,
                        0x11 => state[0xA2] != 0 || state[0xA3] != 0,
                        0x12 => state[0xA4] != 0 || state[0xA5] != 0,
                        _ => false,
                    };
                    if has_sided {
                        continue;
                    }
                    let scan = unsafe { MapVirtualKeyW(u32::from(vk), 0) } as u16;
                    let lp = make_key_lparam(scan, 0, false);
                    let msg = if is_alt && vk != 0x12 { WM_SYSKEYUP } else { WM_KEYUP };
                    unsafe { PostMessageW(hwnd, msg, vk as WPARAM, lp) };
                }
            }
        }
        *state = [0u8; 256];
    }

    pub(crate) fn refresh_routing(st: &mut ThreadState) {
        let ver = ROUTING_VER.load(Ordering::Acquire);
        if st.routing_ver != ver {
            let next = routing_store().lock().clone();
            let old_paused = st.routing.paused;
            let old_routing = std::mem::replace(&mut st.routing, next);
            for (&dev, old_target) in &old_routing.keyboards {
                if !old_paused && old_target.active {
                    let still_same = !st.routing.paused
                        && st.routing.keyboards.get(&dev).is_some_and(|t| t.active && t.hwnd == old_target.hwnd);
                    if !still_same {
                        release_held_keys(st, dev, old_target);
                    }
                }
            }
            if !st.routing.paused {
                let mut init_vc = |key: u64, target: &super::DirectMouseTarget, was_vc: bool| {
                    if target.active && target.virtual_cursor && !was_vc {
                        let w = target.client_w.max(1) as i32;
                        let h = target.client_h.max(1) as i32;
                        let pos = st.mouse_pos.entry(key).or_insert((w / 2, h / 2));
                        pos.0 = pos.0.clamp(0, w - 1);
                        pos.1 = pos.1.clamp(0, h - 1);
                        if let Some(fm) = target.mapping.fast_mouse() {
                            fm.record_motion(0, 0, pos.0, pos.1);
                        }
                        if let Some(wake) = target.wake_event.as_ref() {
                            wake.signal();
                        }
                    }
                };
                for (&dev, target) in &st.routing.mice {
                    let was_vc = !old_paused && old_routing.mice.get(&dev).is_some_and(|t| t.active && t.virtual_cursor);
                    init_vc(dev, target, was_vc);
                }
                if let Some(target) = st.routing.shared_mouse.as_ref() {
                    let was_vc = !old_paused && old_routing.shared_mouse.as_ref().is_some_and(|t| t.active && t.virtual_cursor);
                    init_vc(0, target, was_vc);
                }
            }
            st.routing_ver = ver;
        }
    }

    pub(crate) fn make_key_lparam(make: u16, flags: u16, down: bool) -> LPARAM {
        let scan = (make as usize & 0xFF) << 16;
        let ext = if flags & RI_KEY_E0 != 0 { 1usize << 24 } else { 0 };
        let up = if down { 0 } else { (1usize << 30) | (1usize << 31) };
        (1usize | scan | ext | up | peerparty_protocol::session::FORWARDED_KEY as usize) as LPARAM
    }

    pub(crate) fn direct_keyboard(st: &mut ThreadState, device: u64, vk: u8, make: u16, flags: u16, down: bool) {
        let Some(target) = st.routing.keyboards.get(&device).cloned() else { return };
        if st.routing.paused || !target.active {
            // Still apply key-up transitions to `kb_states` so modifiers/keys released
            // while paused or while an overlay is open never stick when resuming.
            if !down && let Some(state) = st.kb_states.get_mut(&device) {
                state[vk as usize] = 0;
                if let 0xA0..=0xA5 = vk {
                    let left = (vk & !1) as usize;
                    let generic = (0x10 + (vk - 0xA0) / 2) as usize;
                    state[generic] = if state[left] != 0 || state[left + 1] != 0 { 0x80 } else { 0 };
                }
            }
            return;
        }
        // Per-keyboard Win32 modifier table so Keyboard #1's Shift never leaks into Keyboard #2's WM_CHAR!
        let state = st.kb_states.entry(device).or_insert([0u8; 256]);
        state[vk as usize] = if down { 0x80 } else { 0 };
        if let 0xA0..=0xA5 = vk {
            let left = (vk & !1) as usize;
            let generic = (0x10 + (vk - 0xA0) / 2) as usize;
            state[generic] = if state[left] != 0 || state[left + 1] != 0 { 0x80 } else { 0 };
        }
        // Per-keyboard overlay hotkey (Shift+Tab or any watched Shift+<vk>) opens THAT
        // keyboard's instance overlay without interrupting others or forwarding the key.
        if down && (vk == 0x09 || crate::host::input::is_watched_hotkey(u32::from(vk))) && state[0x10] != 0 && state[0x11] == 0 && state[0x12] == 0 {
            // Clear the hotkey before releasing held keys so we don't post an unmatched WM_KEYUP.
            state[vk as usize] = 0;
            OVERLAY_REQ.store(target.instance_idx as u32 + 1, Ordering::Release);
            release_held_keys(st, device, &target);
            return;
        }
        // Lock-free direct SHM write (0 host-tick wait!).
        if let Some(fk) = target.mapping.fast_keyboard() {
            fk.set_key(vk, down);
            if let 0xA0..=0xA5 = vk {
                let generic = 0x10 + (vk - 0xA0) / 2;
                fk.set_key(generic, state[generic as usize] != 0);
            }
        }
        if target.hwnd == 0 {
            return;
        }
        let hwnd = target.hwnd as HWND;
        let is_alt = state[0x12] != 0;
        let msg = match (down, is_alt) {
            (true, false) => WM_KEYDOWN,
            (false, false) => WM_KEYUP,
            (true, true) => WM_SYSKEYDOWN,
            (false, true) => WM_SYSKEYUP,
        };
        let lp = make_key_lparam(make, flags, down);
        unsafe { PostMessageW(hwnd, msg, vk as WPARAM, lp) };
        if down {
            let mut chars = [0u16; 4];
            let scan = if make != 0 { u32::from(make) } else { unsafe { MapVirtualKeyW(u32::from(vk), 0) } };
            let layout = unsafe { GetKeyboardLayout(0) };
            let n = unsafe { ToUnicodeEx(u32::from(vk), scan, state.as_ptr(), chars.as_mut_ptr(), chars.len() as i32, 0, layout) };
            if n > 0 {
                for &ch in &chars[..(n as usize).min(chars.len())] {
                    if ch >= 0x20 || ch == 0x08 || ch == 0x0D || ch == 0x09 {
                        unsafe { PostMessageW(hwnd, WM_CHAR, ch as WPARAM, lp) };
                    }
                }
            }
        }
    }

    pub(crate) fn direct_mouse(st: &mut ThreadState, device: u64, events: &[RawEvent]) {
        let (target, pos_key) = match st.routing.mice.get(&device) {
            Some(t) => (t.clone(), device),
            None => match st.routing.shared_mouse.as_ref() {
                Some(t) => (t.clone(), 0u64),
                None => return,
            },
        };
        if st.routing.paused || !target.active {
            // Apply button-up transitions while paused or blocked by an overlay so mouse
            // buttons released while the overlay is open never stick when resuming.
            if let Some(fm) = target.mapping.fast_mouse() {
                for &ev in events {
                    if let RawEvent::Buttons { up, .. } = ev
                        && up != 0
                    {
                        fm.record_buttons(0, up);
                    }
                }
            }
            return;
        }
        let w = target.client_w.max(1);
        let h = target.client_h.max(1);
        let pos = st.mouse_pos.entry(pos_key).or_insert((w as i32 / 2, h as i32 / 2));
        if target.virtual_cursor
            && let Some(fm) = target.mapping.fast_mouse()
        {
            let shm_pos = fm.cursor_xy();
            if shm_pos != *pos {
                *pos = shm_pos;
            }
        }
        let mut moved = false;
        let hwnd = target.hwnd as HWND;
        for &ev in events {
            match ev {
                RawEvent::Motion { dx, dy, .. } => {
                    if target.virtual_cursor {
                        pos.0 = pos.0.saturating_add(dx).clamp(0, w as i32 - 1);
                        pos.1 = pos.1.saturating_add(dy).clamp(0, h as i32 - 1);
                        if let Some(fm) = target.mapping.fast_mouse() {
                            fm.record_motion(dx, dy, pos.0, pos.1);
                        }
                    } else if let Some(fm) = target.mapping.fast_mouse() {
                        // Live OS cursor mode: write raw deltas at full hardware polling
                        // rate without touching `cursor_packed` (live OS cursor owns that).
                        fm.record_delta(dx, dy);
                    }
                    moved = true;
                }
                RawEvent::Buttons { down, up, .. } => {
                    if let Some(fm) = target.mapping.fast_mouse() {
                        fm.record_buttons(down, up);
                    }
                    if target.virtual_cursor && !hwnd.is_null() {
                        let lp = ((pos.0 as u16 as u32) | ((pos.1 as u16 as u32) << 16)) as LPARAM;
                        let mk = target.mapping.fast_mouse().map_or(0, |fm| {
                            let b = fm.buttons.load(Ordering::Relaxed);
                            let mut w = 0usize;
                            if b & MOUSE_LEFT != 0 { w |= 0x0001; }
                            if b & MOUSE_RIGHT != 0 { w |= 0x0002; }
                            if b & MOUSE_MIDDLE != 0 { w |= 0x0010; }
                            if b & MOUSE_X1 != 0 { w |= 0x0020; }
                            if b & MOUSE_X2 != 0 { w |= 0x0040; }
                            w
                        });
                        for (bit, dmsg, umsg, xhi) in [
                            (MOUSE_LEFT, WM_LBUTTONDOWN, WM_LBUTTONUP, 0usize),
                            (MOUSE_RIGHT, WM_RBUTTONDOWN, WM_RBUTTONUP, 0usize),
                            (MOUSE_MIDDLE, WM_MBUTTONDOWN, WM_MBUTTONUP, 0usize),
                            (MOUSE_X1, WM_XBUTTONDOWN, WM_XBUTTONUP, 1usize << 16),
                            (MOUSE_X2, WM_XBUTTONDOWN, WM_XBUTTONUP, 2usize << 16),
                        ] {
                            if down & bit != 0 {
                                unsafe { PostMessageW(hwnd, dmsg, mk | xhi, lp) };
                            }
                            if up & bit != 0 {
                                unsafe { PostMessageW(hwnd, umsg, mk | xhi, lp) };
                            }
                        }
                    }
                }
                RawEvent::Wheel { delta, .. } => {
                    if let Some(fm) = target.mapping.fast_mouse() {
                        fm.record_wheel(delta);
                    }
                    if target.virtual_cursor && !hwnd.is_null() {
                        let mut pt = POINT { x: pos.0, y: pos.1 };
                        unsafe { ClientToScreen(hwnd, &mut pt) };
                        let lp = ((pt.x as u16 as u32) | ((pt.y as u16 as u32) << 16)) as LPARAM;
                        let wp = ((delta as i16 as u16 as usize) << 16) as WPARAM;
                        unsafe { PostMessageW(hwnd, WM_MOUSEWHEEL, wp, lp) };
                    }
                }
                RawEvent::Key { .. } => {}
            }
        }
        if moved && target.virtual_cursor {
            // Wake GPU compositor immediately so the virtual cursor renders on the very next VBlank.
            if let Some(wake) = target.wake_event.as_ref() {
                wake.signal();
            }
            if !hwnd.is_null() {
                let (cx, cy) = *pos;
                let lp = ((cx as u16 as u32) | ((cy as u16 as u32) << 16)) as LPARAM;
                let mk = target.mapping.fast_mouse().map_or(0usize, |fm| {
                    let b = fm.buttons.load(Ordering::Relaxed);
                    let mut w = 0usize;
                    if b & MOUSE_LEFT != 0 { w |= 0x0001; }
                    if b & MOUSE_RIGHT != 0 { w |= 0x0002; }
                    if b & MOUSE_MIDDLE != 0 { w |= 0x0010; }
                    if b & MOUSE_X1 != 0 { w |= 0x0020; }
                    if b & MOUSE_X2 != 0 { w |= 0x0040; }
                    w
                });
                let post = if let Some(ch) = target.mapping.cursor_channel() {
                    let seq = ch.record_move(mk as u32, cx, cy);
                    let in_flight = st.mouse_move_posted.get(&pos_key).is_some_and(|&(last, at)| {
                        ch.coalescing_active() && last != 0 && !ch.is_move_acked(last) && at.elapsed().as_millis() < 16
                    });
                    if in_flight {
                        false
                    } else {
                        st.mouse_move_posted.insert(pos_key, (seq, Instant::now()));
                        true
                    }
                } else {
                    true
                };
                if post {
                    unsafe { PostMessageW(hwnd, WM_MOUSEMOVE, mk, lp) };
                }
            }
        }
    }

    pub(crate) unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe { proc_inner(h, m, w, l) }))
            .unwrap_or_else(|_| unsafe { DefWindowProcW(h, m, w, l) })
    }

    unsafe fn proc_inner(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        if m == WM_DEVICECHANGE {
            DEVICE_CHANGED.store(true, Ordering::Release);
            DEVICE_CACHE_GEN.fetch_add(1, Ordering::Release);
        } else if m == WM_INPUT {
            let mut raw: RAWINPUT = unsafe { std::mem::zeroed() };
            let mut size = size_of::<RAWINPUT>() as u32;
            let got = unsafe { GetRawInputData(l as HRAWINPUT, RID_INPUT, (&mut raw as *mut RAWINPUT).cast(), &mut size, size_of::<RAWINPUTHEADER>() as u32) };
            if got != u32::MAX && got as usize >= size_of::<RAWINPUTHEADER>() {
                let hdev = raw.header.hDevice as isize;
                let dw_type = raw.header.dwType;
                TLS.with(|cell| {
                    let Ok(mut st) = cell.try_borrow_mut() else { return };
                    refresh_routing(&mut st);
                    let device = resolve_key(&mut st, hdev);
                    match dw_type {
                        RIM_TYPEKEYBOARD => {
                            let k = unsafe { raw.data.keyboard };
                            if let Some(ev) = key_event(device, k.VKey, k.MakeCode, k.Flags) {
                                if let RawEvent::Key { vk, down, .. } = ev {
                                    if down {
                                        note_activity(device, &vk_short_label(vk));
                                    }
                                    direct_keyboard(&mut st, device, vk, k.MakeCode, k.Flags, down);
                                }
                                let mut kbm = super::raw_kbm().lock();
                                kbm.apply(ev);
                            }
                        }
                        RIM_TYPEMOUSE => {
                            let ms = unsafe { raw.data.mouse };
                            let b = unsafe { ms.Anonymous.Anonymous };
                            let events = mouse_events(device, ms.usFlags, b.usButtonFlags, b.usButtonData, ms.lLastX, ms.lLastY);
                            if !events.is_empty() {
                                for &ev in &events {
                                    match ev {
                                        RawEvent::Buttons { down, .. } if down != 0 => {
                                            let lbl = if down & MOUSE_LEFT != 0 {
                                                "L-Click"
                                            } else if down & MOUSE_RIGHT != 0 {
                                                "R-Click"
                                            } else if down & MOUSE_MIDDLE != 0 {
                                                "M-Click"
                                            } else {
                                                "Click"
                                            };
                                            note_activity(device, lbl);
                                        }
                                        RawEvent::Motion { .. } => note_activity(device, "Moving"),
                                        RawEvent::Wheel { .. } => note_activity(device, "Scroll"),
                                        _ => {}
                                    }
                                }
                                direct_mouse(&mut st, device, &events);
                                let mut kbm = super::raw_kbm().lock();
                                for ev in events {
                                    kbm.apply(ev);
                                }
                            }
                        }
                        _ => {}
                    }
                });
            }
        }
        unsafe { DefWindowProcW(h, m, w, l) }
    }
}

#[cfg(windows)]
impl RawInput {
    /// Starts the dedicated high-priority Raw Input thread (`THREAD_PRIORITY_HIGHEST`)
    /// owning the `HWND_MESSAGE` window so `WM_INPUT` wakes immediately with zero
    /// host-tick latency.
    pub(crate) fn start() -> Option<RawInput> {
        use std::sync::mpsc;
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
        use windows_sys::Win32::UI::Input::{RAWINPUTDEVICE, RIDEV_INPUTSINK, RIDEV_REMOVE, RegisterRawInputDevices};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, DispatchMessageW, GetMessageW, HWND_MESSAGE, MSG, RegisterClassW, WNDCLASSW,
        };
        let (tx, rx) = mpsc::channel::<Option<u32>>();
        let join = std::thread::Builder::new()
            .name("peerparty-rawinput".into())
            .spawn(move || {
                unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
                static CLASS: std::sync::Once = std::sync::Once::new();
                let class: Vec<u16> = "peerparty-rawinput".encode_utf16().chain(Some(0)).collect();
                let module = unsafe { GetModuleHandleW(std::ptr::null()) };
                CLASS.call_once(|| {
                    let wc = WNDCLASSW { lpfnWndProc: Some(raw::proc), hInstance: module, lpszClassName: class.as_ptr(), ..unsafe { std::mem::zeroed() } };
                    unsafe { RegisterClassW(&wc) };
                });
                let hwnd = unsafe { CreateWindowExW(0, class.as_ptr(), class.as_ptr(), 0, 0, 0, 0, 0, HWND_MESSAGE, std::ptr::null_mut(), module, std::ptr::null()) };
                if hwnd.is_null() {
                    let _ = tx.send(None);
                    return;
                }
                let devices = [2u16, 6].map(|usage| RAWINPUTDEVICE { usUsagePage: 1, usUsage: usage, dwFlags: RIDEV_INPUTSINK, hwndTarget: hwnd });
                if unsafe { RegisterRawInputDevices(devices.as_ptr(), devices.len() as u32, size_of::<RAWINPUTDEVICE>() as u32) } == 0 {
                    unsafe { DestroyWindow(hwnd) };
                    let _ = tx.send(None);
                    return;
                }
                let tid = unsafe { GetCurrentThreadId() };
                let _ = tx.send(Some(tid));
                let mut msg: MSG = unsafe { std::mem::zeroed() };
                while unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) } > 0 {
                    unsafe { DispatchMessageW(&msg) };
                }
                let remove = [2u16, 6].map(|usage| RAWINPUTDEVICE { usUsagePage: 1, usUsage: usage, dwFlags: RIDEV_REMOVE, hwndTarget: std::ptr::null_mut() });
                unsafe {
                    RegisterRawInputDevices(remove.as_ptr(), remove.len() as u32, size_of::<RAWINPUTDEVICE>() as u32);
                    DestroyWindow(hwnd);
                }
            })
            .ok()?;
        let tid = rx.recv().ok().flatten()?;
        Some(RawInput { thread_id: tid, join: Some(join) })
    }
}

#[cfg(windows)]
impl Drop for RawInput {
    fn drop(&mut self) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_QUIT};
        unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0) };
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}
