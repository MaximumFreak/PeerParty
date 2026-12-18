#[cfg(windows)]
use super::*;
#[cfg(windows)]
pub(super) use raw_win::*;

#[cfg(windows)]
pub(crate) mod raw_win {
    use peerparty_base::sync::Mutex;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::ops::{Deref, DerefMut};
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use peerparty_protocol::input_shm::{
        MOUSE_LEFT, MOUSE_MIDDLE, MOUSE_RIGHT, MOUSE_X1, MOUSE_X2, kbm_device_key,
    };
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
    // Wake events are signaled via `gpu::WakeHandle::signal`.
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_NORMAL,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyboardLayout, MapVirtualKeyW, ToUnicodeEx,
    };
    use windows_sys::Win32::UI::Input::{
        GetRawInputData, GetRawInputDeviceInfoW, GetRawInputDeviceList, HRAWINPUT, RAWINPUT,
        RAWINPUTDEVICELIST, RAWINPUTHEADER, RID_INPUT, RIDI_DEVICENAME,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DefWindowProcW, PostMessageW, WM_CHAR, WM_DEVICECHANGE, WM_INPUT, WM_KEYDOWN, WM_KEYUP,
        WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
        WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_XBUTTONDOWN, WM_XBUTTONUP,
    };

    use super::direct::{
        self, DirectEngine, KbStep, mouse_button_label, note_activity, populate_device_activities,
        vk_short_label,
    };
    use super::{DirectRouting, KbmDeviceInfo, KbmKind, RawEvent};

    /// Set on any HID arrival/removal (`WM_DEVICECHANGE`) so `Pads` retries disconnected
    /// XInput slots immediately instead of waiting out the 2-second backoff, and caches refresh.
    pub(crate) static DEVICE_CHANGED: AtomicBool = AtomicBool::new(false);
    static DEVICE_CACHE_GEN: AtomicU64 = AtomicU64::new(1);
    pub(super) static HOTPLUG_ACTIVE: AtomicBool = AtomicBool::new(false);
    static RAW_HWND: AtomicUsize = AtomicUsize::new(0);
    const WM_APP_REFRESH_ROUTING: u32 = 0x8001;

    pub(crate) const DBT_DEVNODES_CHANGED: usize = 0x0007;
    pub(crate) const DBT_DEVICEARRIVAL: usize = 0x8000;
    pub(crate) const DBT_DEVICEREMOVECOMPLETE: usize = 0x8004;

    /// Returns `true` only for `WM_DEVICECHANGE` events that can add or remove an input
    /// device, ignoring power/config/custom notifications that would cause spurious rescans.
    pub(crate) fn is_relevant_device_change(wparam: usize) -> bool {
        matches!(
            wparam,
            DBT_DEVNODES_CHANGED | DBT_DEVICEARRIVAL | DBT_DEVICEREMOVECOMPLETE
        )
    }

    pub(crate) fn is_hotplug_active() -> bool {
        HOTPLUG_ACTIVE.load(Ordering::Acquire)
    }

    pub(crate) fn set_routing(r: DirectRouting) {
        direct::store_routing(r);
        // Wake `peerparty-rawinput` immediately so pause/reassignment key & button
        // releases flush to game HWNDs without waiting for the next `WM_INPUT`.
        let hwnd = RAW_HWND.load(Ordering::Acquire);
        if hwnd != 0 {
            unsafe { PostMessageW(hwnd as HWND, WM_APP_REFRESH_ROUTING, 0, 0) };
        }
    }

    pub(crate) fn take_overlay_instance() -> Option<usize> {
        direct::take_overlay_instance()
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
        unsafe {
            GetRawInputDeviceInfoW(hdev as _, RIDI_DEVICENAME, std::ptr::null_mut(), &mut len)
        };
        if len == 0 || len > 1024 {
            return None;
        }
        let mut buf = vec![0u16; len as usize + 1];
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
    fn hid_name_cache() -> &'static Mutex<HashMap<String, (Option<String>, String)>> {
        static CACHE: OnceLock<Mutex<HashMap<String, (Option<String>, String)>>> = OnceLock::new();
        CACHE.get_or_init(|| Mutex::new(HashMap::new()))
    }

    /// Reads friendly HID manufacturer + product name from a device interface path (no read access needed).
    pub(crate) fn friendly_kbm_name(path: &str, kind: KbmKind, ordinal: usize) -> (String, String) {
        if let Some((cached_name, badge)) = hid_name_cache().lock().get(path).cloned() {
            let label = cached_name.unwrap_or_else(|| fallback_kbm_name(kind, ordinal));
            return (label, badge);
        }
        let lower = path.to_ascii_lowercase();
        let badge = if lower.contains("acpi") || lower.contains("i8042") || lower.contains("ps2") {
            "PS/2"
        } else if lower.contains("bth") || lower.contains("00001124") || lower.contains("00001812")
        {
            "Bluetooth"
        } else if lower.contains("hid#") {
            "USB"
        } else {
            "HID"
        }
        .to_string();
        let mut resolved = None;
        if lower.contains("hid#") {
            use windows_sys::Win32::Devices::HumanInterfaceDevice::{
                HidD_GetManufacturerString, HidD_GetProductString,
            };
            use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
            use windows_sys::Win32::Storage::FileSystem::{
                CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
            };
            let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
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
                let mfg_ok = unsafe {
                    HidD_GetManufacturerString(
                        h,
                        mfg_buf.as_mut_ptr().cast(),
                        (mfg_buf.len() * 2) as u32,
                    )
                };
                let prod_ok = unsafe {
                    HidD_GetProductString(
                        h,
                        prod_buf.as_mut_ptr().cast(),
                        (prod_buf.len() * 2) as u32,
                    )
                };
                unsafe { CloseHandle(h) };
                let mfg = if mfg_ok {
                    let n = mfg_buf
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(mfg_buf.len());
                    String::from_utf16_lossy(&mfg_buf[..n])
                } else {
                    String::new()
                };
                let prod = if prod_ok {
                    let n = prod_buf
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(prod_buf.len());
                    String::from_utf16_lossy(&prod_buf[..n])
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
        let l = path.to_ascii_lowercase();
        let body = l
            .strip_prefix(r"\\?\")
            .or_else(|| l.strip_prefix(r"\??\"))
            .unwrap_or(&l);
        if body.starts_with("root#")
            || body.starts_with("root\\")
            || body.starts_with("swd#")
            || body.starts_with("swd\\")
        {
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
        if unsafe {
            GetRawInputDeviceList(
                std::ptr::null_mut(),
                &mut n,
                size_of::<RAWINPUTDEVICELIST>() as u32,
            )
        } == u32::MAX
            || n == 0
        {
            return Vec::new();
        }
        let mut list: Vec<RAWINPUTDEVICELIST> = vec![unsafe { std::mem::zeroed() }; n as usize + 8];
        let mut cap = list.len() as u32;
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
    pub(crate) fn list_devices_with_wake(
        wake: Option<Box<dyn FnOnce() + Send>>,
    ) -> Vec<KbmDeviceInfo> {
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

    /// Starts the single process-wide Raw Input listener thread without blocking the caller
    /// (idempotent; shared by launcher UI Touch-to-Identify and active split-screen sessions).
    pub(crate) fn ensure_global_monitor() {
        static STARTED: OnceLock<()> = OnceLock::new();
        STARTED.get_or_init(|| {
            let _ = std::thread::Builder::new()
                .name("peerparty-rawinput".into())
                .spawn(run_raw_input_loop);
        });
    }

    /// Per-thread state on the dedicated `peerparty-rawinput` thread (zero locks on hot path!).
    #[derive(Default)]
    pub(crate) struct ThreadState {
        dev_gen: u64,
        /// `hDevice -> stable kbm_device_key`
        dev_keys: HashMap<isize, u64>,
        pub(crate) engine: DirectEngine,
        mouse_move_posted: HashMap<u64, (u32, Instant)>,
        high_priority: bool,
    }

    impl Deref for ThreadState {
        type Target = DirectEngine;
        fn deref(&self) -> &Self::Target {
            &self.engine
        }
    }

    impl DerefMut for ThreadState {
        fn deref_mut(&mut self) -> &mut Self::Target {
            &mut self.engine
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
            0x10 => {
                if make == 0x36 {
                    0xA1
                } else {
                    0xA0
                }
            }
            0x11 => {
                if e0 {
                    0xA3
                } else {
                    0xA2
                }
            }
            0x12 => {
                if e0 {
                    0xA5
                } else {
                    0xA4
                }
            }
            0xFF => return None,
            v => u8::try_from(v).ok()?,
        };
        Some(RawEvent::Key {
            device,
            vk,
            down: flags & RI_KEY_BREAK == 0,
        })
    }

    /// Stack-allocated batch of up to 3 `RawEvent`s decoded from a single Windows mouse
    /// packet (buttons + wheel + motion), avoiding a heap allocation per `WM_INPUT`.
    #[derive(Clone, Copy, Debug)]
    pub(crate) struct MouseEvents {
        items: [RawEvent; 3],
        len: usize,
    }

    impl MouseEvents {
        fn new() -> Self {
            Self {
                items: [RawEvent::Wheel {
                    device: 0,
                    delta: 0,
                }; 3],
                len: 0,
            }
        }

        fn push(&mut self, ev: RawEvent) {
            if self.len < self.items.len() {
                self.items[self.len] = ev;
                self.len += 1;
            }
        }

        pub(crate) fn as_slice(&self) -> &[RawEvent] {
            &self.items[..self.len]
        }

        pub(crate) fn is_empty(&self) -> bool {
            self.len == 0
        }
    }

    impl Deref for MouseEvents {
        type Target = [RawEvent];
        fn deref(&self) -> &Self::Target {
            self.as_slice()
        }
    }

    impl<const N: usize> PartialEq<[RawEvent; N]> for MouseEvents {
        fn eq(&self, other: &[RawEvent; N]) -> bool {
            self.as_slice() == other.as_slice()
        }
    }

    /// The events in a mouse's raw report: its button changes, wheel and motion.
    pub(crate) fn mouse_events(
        device: u64,
        flags: u16,
        button_flags: u16,
        button_data: u16,
        dx: i32,
        dy: i32,
    ) -> MouseEvents {
        let mut out = MouseEvents::new();
        let (down, up) = BUTTONS.iter().fold((0, 0), |(d, u), (bd, bu, b)| {
            (
                d | if button_flags & bd != 0 { *b } else { 0 },
                u | if button_flags & bu != 0 { *b } else { 0 },
            )
        });
        if down | up != 0 {
            out.push(RawEvent::Buttons { device, down, up });
        }
        if button_flags & RI_MOUSE_WHEEL != 0 {
            out.push(RawEvent::Wheel {
                device,
                delta: i32::from(button_data as i16),
            });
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

    fn release_held_keys_state(state: &mut [u8; 256], target: &super::DirectKbTarget) {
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
                    let msg = if is_alt && vk != 0x12 {
                        WM_SYSKEYUP
                    } else {
                        WM_KEYUP
                    };
                    unsafe { PostMessageW(hwnd, msg, vk as WPARAM, lp) };
                }
            }
        }
        *state = [0u8; 256];
    }

    fn release_held_mouse_buttons(held: u32, pos: (i32, i32), target: &super::DirectMouseTarget) {
        if held == 0 {
            return;
        }
        if let Some(fm) = target.mapping.fast_mouse() {
            fm.record_buttons(0, held);
        }
        let hwnd = target.hwnd as HWND;
        if target.virtual_cursor && !hwnd.is_null() {
            let (cx, cy) = pos;
            let lp = ((cx as u16 as u32) | ((cy as u16 as u32) << 16)) as LPARAM;
            let mk = mouse_wparam(target);
            for (bit, umsg, xhi) in [
                (MOUSE_LEFT, WM_LBUTTONUP, 0usize),
                (MOUSE_RIGHT, WM_RBUTTONUP, 0usize),
                (MOUSE_MIDDLE, WM_MBUTTONUP, 0usize),
                (MOUSE_X1, WM_XBUTTONUP, 1usize << 16),
                (MOUSE_X2, WM_XBUTTONUP, 2usize << 16),
            ] {
                if held & bit != 0 {
                    unsafe { PostMessageW(hwnd, umsg, mk | xhi, lp) };
                }
            }
        }
    }

    pub(crate) fn refresh_routing(st: &mut ThreadState) {
        st.engine.refresh_routing(
            |cur, old| cur.hwnd == old.hwnd,
            |cur, old| {
                std::sync::Arc::ptr_eq(&cur.mapping, &old.mapping)
                    && cur.hwnd == old.hwnd
                    && cur.virtual_cursor == old.virtual_cursor
            },
            release_held_keys_state,
            release_held_mouse_buttons,
        );
    }

    pub(crate) fn make_key_lparam(make: u16, flags: u16, down: bool) -> LPARAM {
        let scan = (make as usize & 0xFF) << 16;
        let ext = if flags & RI_KEY_E0 != 0 {
            1usize << 24
        } else {
            0
        };
        let up = if down {
            0
        } else {
            (1usize << 30) | (1usize << 31)
        };
        (1usize | scan | ext | up | peerparty_protocol::session::FORWARDED_KEY as usize) as LPARAM
    }

    /// Routes a keyboard event through `DirectEngine` (lock-free SHM + `WM_*` messages).
    /// Returns `true` when the event triggered a per-keyboard overlay hotkey so callers
    /// suppress it from `raw_kbm` and clear held keys for that keyboard.
    pub(crate) fn direct_keyboard(
        st: &mut ThreadState,
        device: u64,
        vk: u8,
        make: u16,
        flags: u16,
        down: bool,
    ) -> bool {
        let step = st.engine.apply_keyboard(
            device,
            vk,
            down,
            |v| v == 0x09 || crate::input::is_watched_hotkey(u32::from(v)),
            release_held_keys_state,
        );
        let KbStep::Applied { target, is_alt } = step else {
            return matches!(step, KbStep::HotkeyTriggered);
        };
        if target.hwnd == 0 {
            return false;
        }
        let hwnd = target.hwnd as HWND;
        let msg = match (down, is_alt) {
            (true, false) => WM_KEYDOWN,
            (false, false) => WM_KEYUP,
            (true, true) => WM_SYSKEYDOWN,
            (false, true) => WM_SYSKEYUP,
        };
        let lp = make_key_lparam(make, flags, down);
        unsafe { PostMessageW(hwnd, msg, vk as WPARAM, lp) };
        if down && let Some(state) = st.engine.kb_states.get(&device) {
            let mut chars = [0u16; 4];
            let scan = if make != 0 {
                u32::from(make)
            } else {
                unsafe { MapVirtualKeyW(u32::from(vk), 0) }
            };
            let layout = unsafe { GetKeyboardLayout(0) };
            let n = unsafe {
                ToUnicodeEx(
                    u32::from(vk),
                    scan,
                    state.as_ptr(),
                    chars.as_mut_ptr(),
                    chars.len() as i32,
                    0,
                    layout,
                )
            };
            if n > 0 {
                for &ch in &chars[..(n as usize).min(chars.len())] {
                    if ch >= 0x20 || ch == 0x08 || ch == 0x0D || ch == 0x09 {
                        unsafe { PostMessageW(hwnd, WM_CHAR, ch as WPARAM, lp) };
                    }
                }
            }
        }
        false
    }

    fn apply_kbm_keyboard_event(
        kbm: &mut super::Kbm,
        device: u64,
        ev: RawEvent,
        hotkey_triggered: bool,
    ) {
        if hotkey_triggered {
            if let Some(state) = kbm.keyboards.get_mut(&device) {
                state.keys = [0; peerparty_protocol::input_shm::KEY_WORDS];
            }
        } else {
            kbm.apply(ev);
        }
    }

    fn mouse_wparam(target: &super::DirectMouseTarget) -> usize {
        target.mapping.fast_mouse().map_or(0, |fm| {
            let b = fm.buttons.load(Ordering::Relaxed);
            let mut w = 0usize;
            if b & MOUSE_LEFT != 0 {
                w |= 0x0001;
            }
            if b & MOUSE_RIGHT != 0 {
                w |= 0x0002;
            }
            if b & MOUSE_MIDDLE != 0 {
                w |= 0x0010;
            }
            if b & MOUSE_X1 != 0 {
                w |= 0x0020;
            }
            if b & MOUSE_X2 != 0 {
                w |= 0x0040;
            }
            w
        })
    }

    pub(crate) fn direct_mouse(st: &mut ThreadState, device: u64, events: &[RawEvent]) {
        let Some(applied) = st.engine.apply_mouse(device, events) else {
            return;
        };
        let hwnd = applied.target.hwnd as HWND;
        if applied.target.virtual_cursor && !hwnd.is_null() {
            let (cx, cy) = applied.pos;
            let lp = ((cx as u16 as u32) | ((cy as u16 as u32) << 16)) as LPARAM;
            for &ev in events {
                match ev {
                    RawEvent::Buttons { down, up, .. } => {
                        let mk = mouse_wparam(&applied.target);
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
                    RawEvent::Wheel { delta, .. } => {
                        let mut pt = POINT { x: cx, y: cy };
                        unsafe { ClientToScreen(hwnd, &mut pt) };
                        let wlp = ((pt.x as u16 as u32) | ((pt.y as u16 as u32) << 16)) as LPARAM;
                        let wp = ((delta as i16 as u16 as usize) << 16) as WPARAM;
                        unsafe { PostMessageW(hwnd, WM_MOUSEWHEEL, wp, wlp) };
                    }
                    RawEvent::Motion { .. } | RawEvent::Key { .. } => {}
                }
            }
        }
        if applied.moved && applied.target.virtual_cursor {
            // Wake GPU compositor immediately so the virtual cursor renders on the very next VBlank.
            if let Some(wake) = applied.target.wake_event.as_ref() {
                wake.signal();
            }
            if !hwnd.is_null() {
                let (cx, cy) = applied.pos;
                let lp = ((cx as u16 as u32) | ((cy as u16 as u32) << 16)) as LPARAM;
                let mk = mouse_wparam(&applied.target);
                let post = if let Some(ch) = applied.target.mapping.cursor_channel() {
                    let seq = ch.record_move(mk as u32, cx, cy);
                    let in_flight =
                        st.mouse_move_posted
                            .get(&applied.pos_key)
                            .is_some_and(|&(last, at)| {
                                ch.coalescing_active()
                                    && last != 0
                                    && !ch.is_move_acked(last)
                                    && at.elapsed().as_millis() < 16
                            });
                    if in_flight {
                        false
                    } else {
                        st.mouse_move_posted
                            .insert(applied.pos_key, (seq, Instant::now()));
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
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
            proc_inner(h, m, w, l)
        }))
        .unwrap_or_else(|_| unsafe { DefWindowProcW(h, m, w, l) })
    }

    unsafe fn proc_inner(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        if m == WM_DEVICECHANGE && is_relevant_device_change(w) {
            DEVICE_CHANGED.store(true, Ordering::Release);
            DEVICE_CACHE_GEN.fetch_add(1, Ordering::Release);
            crate::pad::notify_device_change();
        } else if m == WM_APP_REFRESH_ROUTING {
            TLS.with(|cell| {
                if let Ok(mut st) = cell.try_borrow_mut() {
                    refresh_routing(&mut st);
                }
            });
        } else if m == WM_INPUT {
            let mut raw: RAWINPUT = unsafe { std::mem::zeroed() };
            let mut size = size_of::<RAWINPUT>() as u32;
            let got = unsafe {
                GetRawInputData(
                    l as HRAWINPUT,
                    RID_INPUT,
                    (&mut raw as *mut RAWINPUT).cast(),
                    &mut size,
                    size_of::<RAWINPUTHEADER>() as u32,
                )
            };
            if got != u32::MAX && got as usize >= size_of::<RAWINPUTHEADER>() {
                let hdev = raw.header.hDevice as isize;
                let dw_type = raw.header.dwType;
                TLS.with(|cell| {
                    let Ok(mut st) = cell.try_borrow_mut() else {
                        return;
                    };
                    let session = super::session_raw_active();
                    if st.high_priority != session {
                        st.high_priority = session;
                        let prio = if session {
                            THREAD_PRIORITY_HIGHEST
                        } else {
                            THREAD_PRIORITY_NORMAL
                        };
                        unsafe { SetThreadPriority(GetCurrentThread(), prio) };
                    }
                    refresh_routing(&mut st);
                    let device = resolve_key(&mut st, hdev);
                    match dw_type {
                        RIM_TYPEKEYBOARD => {
                            let k = unsafe { raw.data.keyboard };
                            if let Some(ev) = key_event(device, k.VKey, k.MakeCode, k.Flags) {
                                let mut hotkey_triggered = false;
                                if let RawEvent::Key { vk, down, .. } = ev {
                                    if down {
                                        note_activity(device, &vk_short_label(vk));
                                    }
                                    if session {
                                        hotkey_triggered = direct_keyboard(
                                            &mut st, device, vk, k.MakeCode, k.Flags, down,
                                        );
                                    }
                                }
                                if session {
                                    let mut kbm = super::raw_kbm().lock();
                                    apply_kbm_keyboard_event(
                                        &mut kbm,
                                        device,
                                        ev,
                                        hotkey_triggered,
                                    );
                                }
                            }
                        }
                        RIM_TYPEMOUSE => {
                            let ms = unsafe { raw.data.mouse };
                            let b = unsafe { ms.Anonymous.Anonymous };
                            let events = mouse_events(
                                device,
                                ms.usFlags,
                                b.usButtonFlags,
                                b.usButtonData,
                                ms.lLastX,
                                ms.lLastY,
                            );
                            if !events.is_empty() {
                                for &ev in events.as_slice() {
                                    match ev {
                                        RawEvent::Buttons { down, .. } if down != 0 => {
                                            note_activity(device, mouse_button_label(down));
                                        }
                                        RawEvent::Motion { .. } => note_activity(device, "Moving"),
                                        RawEvent::Wheel { .. } => note_activity(device, "Scroll"),
                                        _ => {}
                                    }
                                }
                                if session {
                                    direct_mouse(&mut st, device, events.as_slice());
                                    let mut kbm = super::raw_kbm().lock();
                                    for &ev in events.as_slice() {
                                        kbm.apply(ev);
                                    }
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

    /// Runs the dedicated Windows Raw Input message loop owning the `HWND_MESSAGE` window.
    /// Starts at normal thread priority for launcher UI Touch-to-Identify and dynamically
    /// elevates to `THREAD_PRIORITY_HIGHEST` while a split-screen session is active.
    fn run_raw_input_loop() {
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
            0xB2, 0x55, 0x1E, 0x4D, 0x6F, 0xF1, 0xCF, 0x11, 0x88, 0xCB, 0x00, 0x11, 0x11, 0x00,
            0x00, 0x30,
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
        let module = unsafe { GetModuleHandleW(std::ptr::null()) };
        CLASS.call_once(|| {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(proc),
                hInstance: module,
                lpszClassName: class.as_ptr(),
                ..unsafe { std::mem::zeroed() }
            };
            unsafe { RegisterClassW(&wc) };
        });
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
        if unsafe {
            RegisterRawInputDevices(
                devices.as_ptr(),
                devices.len() as u32,
                size_of::<RAWINPUTDEVICE>() as u32,
            )
        } == 0
        {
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
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        while unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) } > 0 {
            unsafe { DispatchMessageW(&msg) };
        }
        RAW_HWND.store(0, Ordering::Release);
        HOTPLUG_ACTIVE.store(false, Ordering::Release);
        if !dev_notify.is_null() {
            unsafe { UnregisterDeviceNotification(dev_notify) };
        }
        let remove = [2u16, 6].map(|usage| RAWINPUTDEVICE {
            usUsagePage: 1,
            usUsage: usage,
            dwFlags: RIDEV_REMOVE,
            hwndTarget: std::ptr::null_mut(),
        });
        unsafe {
            RegisterRawInputDevices(
                remove.as_ptr(),
                remove.len() as u32,
                size_of::<RAWINPUTDEVICE>() as u32,
            );
            DestroyWindow(hwnd);
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::input_hub::{DirectKbTarget, InputBlock, Kbm};

        #[test]
        fn overlay_hotkey_clears_held_keys_in_raw_kbm_only_for_triggering_keyboard() {
            let dir = std::env::temp_dir();
            let block = InputBlock::create_file(&dir, std::process::id()).expect("shm block");
            let mapping = block.mapping();

            let kb_dev = 0x1111_2222_3333_4444u64;
            let other_dev = 0x5555_6666_7777_8888u64;
            let mut routing = DirectRouting::default();
            routing.keyboards.insert(
                kb_dev,
                DirectKbTarget {
                    instance_idx: 1,
                    mapping: mapping.clone(),
                    hwnd: 0,
                    active: true,
                },
            );
            let mut st = ThreadState::default();
            st.engine.routing = std::sync::Arc::new(routing);

            let mut kbm = Kbm::default();
            // Another keyboard holds a key; it must stay unaffected when `kb_dev` opens the overlay.
            kbm.apply(RawEvent::Key {
                device: other_dev,
                vk: b'D',
                down: true,
            });

            for vk in [b'W', 0xA0] {
                let ev = RawEvent::Key {
                    device: kb_dev,
                    vk,
                    down: true,
                };
                let triggered = direct_keyboard(&mut st, kb_dev, vk, 0, 0, true);
                assert!(!triggered);
                apply_kbm_keyboard_event(&mut kbm, kb_dev, ev, triggered);
            }
            assert!(
                kbm.keyboards
                    .get(&kb_dev)
                    .is_some_and(|kb| kb.is_down(b'W'))
            );
            assert!(
                kbm.keyboards
                    .get(&kb_dev)
                    .is_some_and(|kb| kb.is_down(0xA0))
            );

            // Shift+Tab triggers the per-keyboard overlay hotkey: direct_keyboard returns true,
            // SHM held keys are released, and raw_kbm clears held keys without recording Tab.
            let tab_ev = RawEvent::Key {
                device: kb_dev,
                vk: 0x09,
                down: true,
            };
            let triggered = direct_keyboard(&mut st, kb_dev, 0x09, 0, 0, true);
            assert!(triggered);
            apply_kbm_keyboard_event(&mut kbm, kb_dev, tab_ev, triggered);

            assert_eq!(
                kbm.keyboards.get(&kb_dev).map(|kb| kb.keys),
                Some([0; peerparty_protocol::input_shm::KEY_WORDS])
            );
            assert!(
                kbm.keyboards
                    .get(&other_dev)
                    .is_some_and(|kb| kb.is_down(b'D'))
            );
            let fk = mapping.fast_keyboard().expect("fast keyboard");
            assert!(!fk.read().expect("fk read").is_down(b'W'));
        }
    }
}
