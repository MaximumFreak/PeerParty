#[cfg(windows)]
use super::*;
#[cfg(windows)]
#[path = "raw_enum.rs"]
mod raw_enum;
#[cfg(all(windows, test))]
pub(super) use raw_enum::{combine_hid_name, is_virtual_ghost};
#[cfg(windows)]
pub(super) use raw_enum::{list_devices, list_devices_with_wake};
#[cfg(all(windows, test))]
pub(super) use raw_win::{
    DBT_DEVICEARRIVAL, DBT_DEVICEREMOVECOMPLETE, DBT_DEVNODES_CHANGED, ThreadState, direct_mouse,
    is_relevant_device_change, key_event, mouse_events,
};
#[cfg(windows)]
pub(super) use raw_win::{
    DEVICE_CHANGED, ensure_global_monitor, set_routing, take_overlay_instance,
};

#[cfg(windows)]
pub(crate) mod raw_win {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::ops::Deref;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
    use std::time::Instant;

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
        GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTHEADER, RID_INPUT,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DefWindowProcW, MSG, PM_REMOVE, PeekMessageW, PostMessageW, WM_CHAR, WM_DEVICECHANGE,
        WM_INPUT, WM_INPUTLANGCHANGE, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP,
        WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP,
        WM_SYSKEYDOWN, WM_SYSKEYUP, WM_XBUTTONDOWN, WM_XBUTTONUP,
    };

    use super::direct::{
        self, DirectEngine, KbStep, mouse_button_label, note_activity, vk_short_label,
    };
    use super::{DirectRouting, RawEvent};

    use super::raw_enum::{device_path_of, run_raw_input_loop};

    /// Set on any HID arrival/removal (`WM_DEVICECHANGE`) so `Pads` retries disconnected
    /// XInput slots immediately instead of waiting out the 2-second backoff, and caches refresh.
    pub(crate) static DEVICE_CHANGED: AtomicBool = AtomicBool::new(false);
    pub(super) static DEVICE_CACHE_GEN: AtomicU64 = AtomicU64::new(1);
    pub(super) use crate::pad_common::RAW_HOTPLUG_ACTIVE as HOTPLUG_ACTIVE;
    pub(super) static RAW_HWND: AtomicUsize = AtomicUsize::new(0);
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

    pub(crate) fn set_routing(r: DirectRouting) -> Option<DirectRouting> {
        let prev = direct::store_routing(r);
        // Wake `peerparty-rawinput` immediately so pause/reassignment key & button
        // releases flush to game HWNDs without waiting for the next `WM_INPUT`.
        let hwnd = RAW_HWND.load(Ordering::Acquire);
        if hwnd != 0 {
            // SAFETY: `PostMessageW` is thread-safe and ignores stale/destroyed HWNDs.
            unsafe { PostMessageW(hwnd as HWND, WM_APP_REFRESH_ROUTING, 0, 0) };
        }
        prev
    }

    pub(crate) fn take_overlay_instance() -> Option<usize> {
        direct::take_overlay_instance()
    }

    pub(super) const RIM_TYPEMOUSE: u32 = 0;
    pub(super) const RIM_TYPEKEYBOARD: u32 = 1;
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

    const MAX_WM_INPUT_BURST: usize = 64;

    #[derive(Clone, Copy)]
    enum PendingKbm {
        Key {
            device: u64,
            ev: RawEvent,
            hotkey_triggered: bool,
        },
        Event(RawEvent),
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
        cached_hkl: Option<isize>,
        raw_burst: Vec<RAWINPUT>,
        kbm_burst: Vec<PendingKbm>,
        wake_burst: Vec<std::sync::Arc<peerparty_base::wake::WakeHandle>>,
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
            if let Some(slot) = self.items.get_mut(self.len) {
                *slot = ev;
                self.len += 1;
            }
        }

        pub(crate) fn as_slice(&self) -> &[RawEvent] {
            self.items.get(..self.len).unwrap_or(&[])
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
        if button_flags & 0x03FF != 0 {
            let (down, up) = BUTTONS.iter().fold((0, 0), |(d, u), (bd, bu, b)| {
                (
                    d | if button_flags & bd != 0 { *b } else { 0 },
                    u | if button_flags & bu != 0 { *b } else { 0 },
                )
            });
            if down | up != 0 {
                out.push(RawEvent::Buttons { device, down, up });
            }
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

    pub(crate) fn resolve_key(st: &mut ThreadState, hdev: isize, cur_gen: u64) -> u64 {
        if st.dev_gen != cur_gen {
            st.dev_gen = cur_gen;
            st.dev_keys.clear();
            st.mouse_move_posted.clear();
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
                if state.get(vk as usize).copied().unwrap_or(0) != 0 {
                    let has_sided = match vk {
                        0x10 => state[0xA0] != 0 || state[0xA1] != 0,
                        0x11 => state[0xA2] != 0 || state[0xA3] != 0,
                        0x12 => state[0xA4] != 0 || state[0xA5] != 0,
                        _ => false,
                    };
                    if has_sided {
                        continue;
                    }
                    // SAFETY: `MapVirtualKeyW` accepts any virtual-key code and has no pointer args.
                    let scan = unsafe { MapVirtualKeyW(u32::from(vk), 0) } as u16;
                    let lp = make_key_lparam(scan, 0, false);
                    let msg = if is_alt && vk != 0x12 {
                        WM_SYSKEYUP
                    } else {
                        WM_KEYUP
                    };
                    // SAFETY: `PostMessageW` is thread-safe and ignores invalid HWNDs.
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
                    // SAFETY: `PostMessageW` is thread-safe and ignores invalid HWNDs.
                    unsafe { PostMessageW(hwnd, umsg, mk | xhi, lp) };
                }
            }
        }
    }

    pub(crate) fn refresh_routing(st: &mut ThreadState) {
        st.engine.refresh_routing(
            crate::input_hub::session::generation(),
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
        let KbStep::Applied { hwnd, is_alt } = step else {
            return matches!(step, KbStep::HotkeyTriggered);
        };
        if hwnd == 0 {
            return false;
        }
        let hwnd = hwnd as HWND;
        let msg = match (down, is_alt) {
            (true, false) => WM_KEYDOWN,
            (false, false) => WM_KEYUP,
            (true, true) => WM_SYSKEYDOWN,
            (false, true) => WM_SYSKEYUP,
        };
        let lp = make_key_lparam(make, flags, down);
        // SAFETY: `PostMessageW` is thread-safe and ignores invalid HWNDs.
        unsafe { PostMessageW(hwnd, msg, vk as WPARAM, lp) };
        if down
            && !is_non_char_vk(u16::from(vk))
            && let Some(state) = st.engine.kb_states.get(&device)
        {
            let mut chars = [0u16; 4];
            let scan = if make != 0 {
                u32::from(make)
            } else {
                // SAFETY: `MapVirtualKeyW` accepts any virtual-key code with no pointer args.
                unsafe { MapVirtualKeyW(u32::from(vk), 0) }
            };
            let layout = match st.cached_hkl {
                Some(hkl) => hkl as _,
                None => {
                    // SAFETY: Passing 0 queries the current thread's active keyboard layout handle.
                    let hkl = unsafe { GetKeyboardLayout(0) };
                    st.cached_hkl = Some(hkl as isize);
                    hkl
                }
            };
            // SAFETY: `state` is 256 bytes and `chars` has length matching `chars.len()`.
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
                for &ch in chars.iter().take(n as usize) {
                    if ch >= 0x20 || ch == 0x08 || ch == 0x0D || ch == 0x09 {
                        // SAFETY: `PostMessageW` is thread-safe and ignores invalid HWNDs.
                        unsafe { PostMessageW(hwnd, WM_CHAR, ch as WPARAM, lp) };
                    }
                }
            }
        }
        false
    }

    /// Returns `true` for virtual-key codes that never produce a `WM_CHAR` message
    /// (modifiers, function keys, navigation/arrow keys, and lock keys).
    fn is_non_char_vk(vk: u16) -> bool {
        matches!(
            vk,
            0x10..=0x12 // Shift, Ctrl, Alt
                | 0x14 // Caps Lock
                | 0x21..=0x2F // Page Up/Down, End, Home, arrows, Select..Help
                | 0x5B..=0x5D // Left/Right Win, Apps
                | 0x70..=0x87 // F1..F24
                | 0x90..=0x91 // Num Lock, Scroll Lock
                | 0xA0..=0xA5 // L/R Shift, Ctrl, Alt
        )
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

    fn record_unique_arc<T>(list: &mut Vec<std::sync::Arc<T>>, item: &std::sync::Arc<T>) {
        if !list
            .iter()
            .any(|existing| std::sync::Arc::ptr_eq(existing, item))
        {
            list.push(std::sync::Arc::clone(item));
        }
    }

    #[cfg(test)]
    pub(crate) fn direct_mouse(st: &mut ThreadState, device: u64, events: &[RawEvent]) {
        direct_mouse_inner(st, device, events, None);
    }

    fn direct_mouse_inner(
        st: &mut ThreadState,
        device: u64,
        events: &[RawEvent],
        wake_burst: Option<&mut Vec<std::sync::Arc<peerparty_base::wake::WakeHandle>>>,
    ) {
        let Some(applied) = st.engine.apply_mouse(device, events) else {
            return;
        };
        let hwnd = applied.target.hwnd as HWND;
        let mk = if applied.target.virtual_cursor && !hwnd.is_null() {
            mouse_wparam(applied.target)
        } else {
            0
        };
        if applied.target.virtual_cursor && !hwnd.is_null() {
            let (cx, cy) = applied.pos;
            let lp = ((cx as u16 as u32) | ((cy as u16 as u32) << 16)) as LPARAM;
            for &ev in events {
                match ev {
                    RawEvent::Buttons { down, up, .. } => {
                        for (bit, dmsg, umsg, xhi) in [
                            (MOUSE_LEFT, WM_LBUTTONDOWN, WM_LBUTTONUP, 0usize),
                            (MOUSE_RIGHT, WM_RBUTTONDOWN, WM_RBUTTONUP, 0usize),
                            (MOUSE_MIDDLE, WM_MBUTTONDOWN, WM_MBUTTONUP, 0usize),
                            (MOUSE_X1, WM_XBUTTONDOWN, WM_XBUTTONUP, 1usize << 16),
                            (MOUSE_X2, WM_XBUTTONDOWN, WM_XBUTTONUP, 2usize << 16),
                        ] {
                            if down & bit != 0 {
                                // SAFETY: `PostMessageW` is thread-safe and ignores invalid HWNDs.
                                unsafe { PostMessageW(hwnd, dmsg, mk | xhi, lp) };
                            }
                            if up & bit != 0 {
                                // SAFETY: `PostMessageW` is thread-safe and ignores invalid HWNDs.
                                unsafe { PostMessageW(hwnd, umsg, mk | xhi, lp) };
                            }
                        }
                    }
                    RawEvent::Wheel { delta, .. } => {
                        let mut pt = POINT { x: cx, y: cy };
                        // SAFETY: `pt` is a valid mutable `POINT`; `ClientToScreen` ignores bad HWNDs.
                        unsafe { ClientToScreen(hwnd, &mut pt) };
                        let wlp = ((pt.x as u16 as u32) | ((pt.y as u16 as u32) << 16)) as LPARAM;
                        let wp = ((delta as i16 as u16 as usize) << 16) as WPARAM;
                        // SAFETY: `PostMessageW` is thread-safe and ignores invalid HWNDs.
                        unsafe { PostMessageW(hwnd, WM_MOUSEWHEEL, wp, wlp) };
                    }
                    RawEvent::Motion { .. } | RawEvent::Key { .. } => {}
                }
            }
        }
        if applied.moved && applied.target.virtual_cursor {
            // Wake GPU compositor once per distinct target per burst so the virtual cursor
            // renders on the very next VBlank without redundant `SetEvent` syscalls.
            if let Some(wake) = applied.target.wake_event.as_ref() {
                if let Some(wakes) = wake_burst {
                    record_unique_arc(wakes, wake);
                } else {
                    wake.signal();
                }
            }
            if !hwnd.is_null() {
                let (cx, cy) = applied.pos;
                let lp = ((cx as u16 as u32) | ((cy as u16 as u32) << 16)) as LPARAM;
                let post = if let Some(ch) = applied.target.mapping.cursor_channel() {
                    let seq = ch.record_move(mk as u32, cx, cy);
                    let now = Instant::now();
                    let in_flight =
                        st.mouse_move_posted
                            .get(&applied.pos_key)
                            .is_some_and(|&(last, at)| {
                                ch.coalescing_active()
                                    && last != 0
                                    && !ch.is_move_acked(last)
                                    && now.saturating_duration_since(at).as_millis() < 16
                            });
                    if in_flight {
                        false
                    } else {
                        if st.mouse_move_posted.len() >= 64 {
                            st.mouse_move_posted.retain(|_, &mut (_, at)| {
                                now.saturating_duration_since(at).as_millis() < 16
                            });
                            if st.mouse_move_posted.len() >= 64 {
                                st.mouse_move_posted.clear();
                            }
                        }
                        st.mouse_move_posted.insert(applied.pos_key, (seq, now));
                        true
                    }
                } else {
                    true
                };
                if post {
                    // SAFETY: `PostMessageW` is thread-safe and ignores invalid HWNDs.
                    unsafe { PostMessageW(hwnd, WM_MOUSEMOVE, mk, lp) };
                }
            }
        }
    }

    /// Window procedure for the `peerparty-rawinput` message-only window.
    ///
    /// # Safety
    /// Must only be invoked by Windows as the `WNDPROC` for a valid message dispatch.
    pub(crate) unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: Caller guarantees valid Win32 window procedure parameters.
            unsafe { proc_inner(h, m, w, l) }
        }))
        .unwrap_or_else(|_| {
            // SAFETY: Forwarding unhandled messages to `DefWindowProcW` is valid for any WNDPROC call.
            unsafe { DefWindowProcW(h, m, w, l) }
        })
    }

    /// Reads one `WM_INPUT` payload into `raw` and returns `true` when at least a header was read.
    unsafe fn read_raw_input(lparam: LPARAM, raw: &mut RAWINPUT) -> bool {
        let mut size = size_of::<RAWINPUT>() as u32;
        // SAFETY: `raw` is a properly sized mutable `RAWINPUT` buffer matching `&mut size`.
        let got = unsafe {
            GetRawInputData(
                lparam as HRAWINPUT,
                RID_INPUT,
                (raw as *mut RAWINPUT).cast(),
                &mut size,
                size_of::<RAWINPUTHEADER>() as u32,
            )
        };
        got != u32::MAX && got as usize >= size_of::<RAWINPUTHEADER>()
    }

    /// Processes a `WM_INPUT` message together with up to `MAX_WM_INPUT_BURST - 1` queued
    /// `WM_INPUT` messages using reusable scratch buffers on `ThreadState`. Calls
    /// `DefWindowProcW` only for the extra drained messages; the caller must call
    /// `DefWindowProcW` for the initial message.
    ///
    /// # Safety
    /// Must only be invoked on the `peerparty-rawinput` message-loop thread with a valid
    /// `WM_INPUT` message handle/HWND.
    pub(super) unsafe fn handle_wm_input_burst(
        first_hwnd: HWND,
        _first_wparam: WPARAM,
        first_lparam: LPARAM,
    ) {
        TLS.with(|cell| {
            let Ok(mut st) = cell.try_borrow_mut() else {
                return;
            };
            let mut raw_burst = std::mem::take(&mut st.raw_burst);
            let mut kbm_burst = std::mem::take(&mut st.kbm_burst);
            let mut wake_burst = std::mem::take(&mut st.wake_burst);
            raw_burst.clear();
            kbm_burst.clear();
            wake_burst.clear();

            // SAFETY: `RAWINPUT` is a plain C struct where all-zero bytes are valid.
            let mut raw: RAWINPUT = unsafe { std::mem::zeroed() };
            // SAFETY: Caller guarantees `first_lparam` is a valid `HRAWINPUT`.
            if unsafe { read_raw_input(first_lparam, &mut raw) } {
                raw_burst.push(raw);
            }

            // SAFETY: `MSG` is a plain C struct where all-zero bytes are valid.
            let mut next: MSG = unsafe { std::mem::zeroed() };
            while raw_burst.len() < MAX_WM_INPUT_BURST {
                // SAFETY: `next` is a valid mutable `MSG` buffer; filtering to `WM_INPUT`
                // with `PM_REMOVE` drains queued raw packets without dispatching other messages.
                let has_next = unsafe {
                    PeekMessageW(&mut next, first_hwnd, WM_INPUT, WM_INPUT, PM_REMOVE) != 0
                };
                if !has_next {
                    break;
                }
                // SAFETY: `RAWINPUT` is a plain C struct where all-zero bytes are valid.
                let mut extra: RAWINPUT = unsafe { std::mem::zeroed() };
                // SAFETY: `next.lParam` came from a live queued `WM_INPUT` message.
                if unsafe { read_raw_input(next.lParam, &mut extra) } {
                    raw_burst.push(extra);
                }
                // SAFETY: `DefWindowProcW` performs required cleanup for drained `WM_INPUT`.
                unsafe { DefWindowProcW(next.hwnd, next.message, next.wParam, next.lParam) };
            }

            if raw_burst.is_empty() {
                st.raw_burst = raw_burst;
                st.kbm_burst = kbm_burst;
                st.wake_burst = wake_burst;
                return;
            }

            let session = super::session_raw_active();
            if st.high_priority != session {
                st.high_priority = session;
                let prio = if session {
                    THREAD_PRIORITY_HIGHEST
                } else {
                    THREAD_PRIORITY_NORMAL
                };
                // SAFETY: `GetCurrentThread()` returns a valid pseudo-handle for this thread.
                unsafe { SetThreadPriority(GetCurrentThread(), prio) };
            }
            refresh_routing(&mut st);

            let cur_gen = DEVICE_CACHE_GEN.load(Ordering::Acquire);
            let mut burst_act = crate::input_hub::direct::BurstActivity::default();
            for raw in raw_burst.drain(..) {
                let device = resolve_key(&mut st, raw.header.hDevice as isize, cur_gen);
                match raw.header.dwType {
                    RIM_TYPEKEYBOARD => {
                        // SAFETY: `dwType == RIM_TYPEKEYBOARD` guarantees `data.keyboard` is active.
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
                                kbm_burst.push(PendingKbm::Key {
                                    device,
                                    ev,
                                    hotkey_triggered,
                                });
                            }
                        }
                    }
                    RIM_TYPEMOUSE => {
                        // SAFETY: `dwType == RIM_TYPEMOUSE` guarantees `data.mouse` is active.
                        let ms = unsafe { raw.data.mouse };
                        // SAFETY: `RAWMOUSE::Anonymous::Anonymous` is the active union member for button flags/data.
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
                                    RawEvent::Motion { .. } => burst_act.note_move(device),
                                    RawEvent::Wheel { .. } => burst_act.note_scroll(device),
                                    _ => {}
                                }
                            }
                            if session {
                                direct_mouse_inner(
                                    &mut st,
                                    device,
                                    events.as_slice(),
                                    Some(&mut wake_burst),
                                );
                                for &ev in events.as_slice() {
                                    kbm_burst.push(PendingKbm::Event(ev));
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            burst_act.flush();

            // Signal each distinct target compositor once per burst before locking `raw_kbm`.
            for wake in wake_burst.drain(..) {
                wake.signal();
            }

            if !kbm_burst.is_empty() {
                let mut kbm = super::raw_kbm().lock();
                for item in kbm_burst.drain(..) {
                    match item {
                        PendingKbm::Key {
                            device,
                            ev,
                            hotkey_triggered,
                        } => apply_kbm_keyboard_event(&mut kbm, device, ev, hotkey_triggered),
                        PendingKbm::Event(ev) => kbm.apply(ev),
                    }
                }
            }

            st.raw_burst = raw_burst;
            st.kbm_burst = kbm_burst;
            st.wake_burst = wake_burst;
        });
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
        } else if m == WM_INPUTLANGCHANGE {
            TLS.with(|cell| {
                if let Ok(mut st) = cell.try_borrow_mut() {
                    st.cached_hkl = None;
                }
            });
        } else if m == WM_INPUT {
            // SAFETY: Caller guarantees valid Win32 `WM_INPUT` parameters.
            unsafe { handle_wm_input_burst(h, w, l) };
        }
        // SAFETY: Forwarding to `DefWindowProcW` is valid for any WNDPROC call.
        unsafe { DefWindowProcW(h, m, w, l) }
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

        #[test]
        fn record_unique_arc_deduplicates_by_pointer_preserving_order() {
            let a = std::sync::Arc::new(1u32);
            let b = std::sync::Arc::new(2u32);
            let a_dup = std::sync::Arc::clone(&a);
            let mut wakes = Vec::new();
            record_unique_arc(&mut wakes, &a);
            record_unique_arc(&mut wakes, &a_dup);
            record_unique_arc(&mut wakes, &b);
            record_unique_arc(&mut wakes, &a);
            assert_eq!(wakes.len(), 2);
            assert!(wakes.first().is_some_and(|w| std::sync::Arc::ptr_eq(w, &a)));
            assert!(wakes.get(1).is_some_and(|w| std::sync::Arc::ptr_eq(w, &b)));
        }

        #[test]
        fn is_non_char_vk_classifies_modifiers_fn_nav_and_chars() {
            // Modifiers (generic + left/right + Win/Apps).
            for vk in [
                0x10, 0x11, 0x12, 0x5B, 0x5C, 0x5D, 0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5,
            ] {
                assert!(
                    is_non_char_vk(vk),
                    "expected modifier vk {vk:#x} to skip ToUnicodeEx"
                );
            }
            // Function keys F1..=F24.
            for vk in 0x70..=0x87 {
                assert!(
                    is_non_char_vk(vk),
                    "expected function vk {vk:#x} to skip ToUnicodeEx"
                );
            }
            // Lock and nav/arrow keys.
            for vk in [
                0x14, 0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27, 0x28, 0x2D, 0x2E, 0x2F, 0x90, 0x91,
            ] {
                assert!(
                    is_non_char_vk(vk),
                    "expected nav/lock vk {vk:#x} to skip ToUnicodeEx"
                );
            }
            // Printable and control-char keys must still translate via ToUnicodeEx.
            for vk in [
                u16::from(b'A'),
                u16::from(b'Z'),
                u16::from(b'0'),
                0x08,
                0x09,
                0x0D,
                0x1B,
                0x20,
                0xBA,
            ] {
                assert!(!is_non_char_vk(vk), "expected char vk {vk:#x} to translate");
            }
        }
    }
}
