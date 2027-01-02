//! The overlay host's Unix/Linux input, window, and Game Bar shims.
//!
//! - `input`: thread-safe event queue and live key-state bitmap fed by the Linux X11
//!   compositor window (`x11.rs`), powering `Shift+Tab`, `Ctrl+Alt+*`, `Esc`, and
//!   mouse/keyboard editing inside Layout Studio and overlays on Linux/SteamOS.
//! - `window`: layered overlay window placeholder (on Linux/SteamOS, overlays go inside
//!   the game's frames via `frame.rs` or onto the Vulkan compositor swap chain).
//! - `gamebar`: Windows Game Bar stub (not present on Linux).

/// Thread-safe event queue and live key-state bitmap for Unix overlay/shell input.
pub mod input {
    use peerparty_base::sync::Mutex;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

    pub use peerparty_input::Input;

    static CAPTURED: AtomicBool = AtomicBool::new(false);
    /// Hook registered by `x11::input` to discard queued forwarded X11 events without
    /// introducing a `unix <-> x11` module cycle.
    static DISCARD_HOOK: OnceLock<fn(Option<usize>)> = OnceLock::new();

    /// Registers the X11 forwarded-input discard hook.
    pub(crate) fn set_discard_hook(f: fn(Option<usize>)) {
        let _ = DISCARD_HOOK.set(f);
    }

    fn discard_forwarded(mon: Option<usize>) {
        if let Some(f) = DISCARD_HOOK.get() {
            f(mon);
        }
    }
    /// Monitor index currently owning captured input (`usize::MAX` = any monitor).
    static CAPTURE_MONITOR: AtomicUsize = AtomicUsize::new(usize::MAX);
    /// Maximum distinct monitor cursor entries retained in `LAST_CURSOR`.
    const MAX_CURSOR_MONITORS: usize = 16;
    /// Last desktop-space cursor coordinates observed from X11/Wayland pointer events,
    /// stored per originating monitor index so uncaptured motion on another monitor never
    /// clobbers the captured monitor's last position, and mixed-DPI layouts with overlapping
    /// bounds never cross-match monitors.
    static LAST_CURSOR: Mutex<Vec<(Option<usize>, i32, i32)>> = Mutex::new(Vec::new());
    static KEYS_DOWN: [AtomicBool; 256] = [const { AtomicBool::new(false) }; 256];
    static HOTKEY_HIT: AtomicU32 = AtomicU32::new(0);
    static QUEUE: Mutex<Vec<Input>> = Mutex::new(Vec::new());

    /// Serializes cross-crate tests that mutate the shared input queue/cursor state.
    pub static TEST_LOCK: Mutex<()> = Mutex::new(());

    /// No-op on Unix (Windows hook heartbeat compatibility shim).
    pub fn heartbeat() {}

    /// No-op on Unix (Windows hook start compatibility shim).
    pub fn start() {}

    /// No-op on Unix (hardware cursor bounds are handled by the compositor).
    pub fn set_hardware_cursor(_on: bool, _bounds: Option<(i32, i32, i32, i32)>) {}

    /// Current monitor owning captured input (`None` = any monitor).
    fn capture_monitor() -> Option<usize> {
        let target = CAPTURE_MONITOR.load(Ordering::Acquire);
        (target != usize::MAX).then_some(target)
    }

    /// Restricts captured input to events arriving on `mon` (or any monitor when `None`).
    pub fn set_capture_monitor(mon: Option<usize>) {
        let next = mon.unwrap_or(usize::MAX);
        let prev = CAPTURE_MONITOR.swap(next, Ordering::AcqRel);
        if prev != next && is_captured() {
            discard_forwarded(mon);
        }
    }

    /// True if events from `monitor` should feed the captured overlay/shell queue.
    pub fn accepts_input_from(monitor: usize) -> bool {
        let target = CAPTURE_MONITOR.load(Ordering::Acquire);
        target == usize::MAX || target == monitor
    }

    /// True if UI input capture is currently active for `monitor`.
    pub fn is_captured_on(monitor: usize) -> bool {
        is_captured() && accepts_input_from(monitor)
    }

    /// Enables or disables UI input capture for the overlay/shell queue.
    pub fn capture(on: bool) {
        let was = CAPTURED.swap(on, Ordering::AcqRel);
        if !was && on {
            // Drop queued X11 game presses for the captured monitor (leaving unblocked
            // monitors' queued X11 fallback events intact), and release held fallback
            // keys/buttons when capture is unscoped (monitor-scoped callers release
            // fallback state only when the focused game pane itself is blocked).
            let target = capture_monitor();
            discard_forwarded(target);
            if target.is_none() {
                peerparty_input::input_hub::linux_raw::release_x11_fallback();
            }
        } else if was && !on {
            CAPTURE_MONITOR.store(usize::MAX, Ordering::Release);
            QUEUE.lock().clear();
        }
    }

    /// Returns whether UI input capture is currently active.
    pub fn is_captured() -> bool {
        CAPTURED.load(Ordering::Acquire)
    }

    /// Configures the virtual-key codes monitored as overlay hotkeys.
    pub fn watch_hotkeys(vks: &[u32]) {
        peerparty_input::input_hub::linux_raw::set_watched_hotkeys(vks);
    }

    /// Returns and clears the most recently triggered watched hotkey, if any.
    pub fn take_hotkey() -> Option<u32> {
        let v = HOTKEY_HIT.swap(0, Ordering::AcqRel);
        (v != 0).then_some(v)
    }

    /// Drains all queued captured input events.
    pub fn take() -> Vec<Input> {
        std::mem::take(&mut *QUEUE.lock())
    }

    /// Returns whether any captured input events are waiting in the queue.
    pub fn pending() -> bool {
        !QUEUE.lock().is_empty()
    }

    /// Returns whether virtual-key code `vk` is currently held down.
    pub fn key_down(vk: i32) -> bool {
        usize::try_from(vk)
            .ok()
            .and_then(|i| KEYS_DOWN.get(i))
            .is_some_and(|b| b.load(Ordering::Acquire))
    }

    /// Returns whether either Alt key is currently held down.
    pub fn alt_down() -> bool {
        key_down(0x12) || key_down(0xA4) || key_down(0xA5)
    }

    /// Global key-state polling (`KEYS_DOWN`) is disabled on Unix while UI capture is active:
    /// keys arrive monitor-scoped through `x11.rs` -> `push_key_on` -> `QUEUE`, so polling
    /// `KEYS_DOWN` would bypass `CAPTURE_MONITOR` and let an unblocked monitor dismiss
    /// another monitor's overlay or shell.
    pub fn allow_global_key_poll() -> bool {
        false
    }

    /// Global `Esc` polling is disabled on Unix: `Esc` arrives monitor-scoped through
    /// `x11.rs` -> `push_key_on` -> `QUEUE`, so polling `KEYS_DOWN[0x1B]` would bypass
    /// `CAPTURE_MONITOR` and let an unblocked monitor dismiss another monitor's shell.
    pub fn global_esc_down() -> bool {
        false
    }

    /// Records a key transition from `monitor` into `KEYS_DOWN`, routes it to the captured
    /// UI queue only when capture is active on `monitor` (or unscoped), and returns `true`
    /// if the event was consumed by UI capture.
    pub fn push_key_on(monitor: usize, vk: u32, down: bool) -> bool {
        if let Some(slot) = KEYS_DOWN.get(vk as usize) {
            slot.store(down, Ordering::Release);
        }
        // Mirror L/R modifiers onto generic Shift/Ctrl/Alt VKs expected by `host/mod.rs`.
        let mirror = match vk {
            0xA0 | 0xA1 => Some((0x10usize, key_down(0xA0) || key_down(0xA1))),
            0xA2 | 0xA3 => Some((0x11usize, key_down(0xA2) || key_down(0xA3))),
            0xA4 | 0xA5 => Some((0x12usize, key_down(0xA4) || key_down(0xA5))),
            _ => None,
        };
        if let Some((idx, pressed)) = mirror
            && let Some(slot) = KEYS_DOWN.get(idx)
        {
            slot.store(pressed, Ordering::Release);
        }
        if is_captured() {
            if accepts_input_from(monitor) {
                let mut q = QUEUE.lock();
                if q.len() < 512 {
                    q.push(Input::Key { vk, down });
                }
                return true;
            }
            return false;
        }
        if down
            && key_down(0x10)
            && !alt_down()
            && peerparty_input::input_hub::linux_raw::is_watched_hotkey(vk)
        {
            HOTKEY_HIT.store(vk, Ordering::Release);
        }
        false
    }

    /// Enqueues a relative pointer movement delta while UI input is captured.
    pub fn push_move(dx: i32, dy: i32) {
        if !is_captured() || (dx == 0 && dy == 0) {
            return;
        }
        let mut q = QUEUE.lock();
        if let Some(Input::Move { dx: px, dy: py }) = q.last_mut() {
            *px = px.saturating_add(dx);
            *py = py.saturating_add(dy);
            return;
        }
        if q.len() < 512 {
            q.push(Input::Move { dx, dy });
        }
    }

    /// Records the latest desktop-space pointer position without a monitor tag (used by
    /// unscoped callers and tests).
    pub fn record_cursor_pos(x: i32, y: i32) {
        let mut c = LAST_CURSOR.lock();
        c.clear();
        c.push((None, x, y));
    }

    /// Records the latest desktop-space pointer position observed on `monitor` (even when
    /// uncaptured) without clobbering other monitors' last positions, so monitor-scoped
    /// consumers never lose the captured monitor's coordinates or confuse overlapping
    /// mixed-DPI bounds.
    pub fn record_cursor_pos_on(monitor: usize, x: i32, y: i32) {
        let mut c = LAST_CURSOR.lock();
        if let Some((m, px, py)) = c.last_mut()
            && *m == Some(monitor)
        {
            *px = x;
            *py = y;
            return;
        }
        c.retain(|&(m, _, _)| m.is_some() && m != Some(monitor));
        if c.len() >= MAX_CURSOR_MONITORS {
            let drop_count = c.len() - MAX_CURSOR_MONITORS + 1;
            c.drain(0..drop_count);
        }
        c.push((Some(monitor), x, y));
    }

    /// Clears recorded cursor coordinates (tests only).
    #[cfg(test)]
    pub(super) fn clear_last_cursor() {
        LAST_CURSOR.lock().clear();
    }

    /// Last desktop-space pointer coordinates seen from X11/Wayland, if any.
    pub fn last_cursor_pos() -> Option<(i32, i32)> {
        LAST_CURSOR.lock().last().map(|&(_, x, y)| (x, y))
    }

    /// Last desktop-space pointer coordinates seen on `monitor` (or unscoped when recorded
    /// without a monitor tag).
    pub fn last_cursor_pos_on(monitor: usize) -> Option<(i32, i32)> {
        let c = LAST_CURSOR.lock();
        c.iter()
            .rev()
            .find_map(|&(m, x, y)| (m == Some(monitor)).then_some((x, y)))
            .or_else(|| {
                c.iter()
                    .rev()
                    .find_map(|&(m, x, y)| m.is_none().then_some((x, y)))
            })
    }

    fn push_pos_queued(x: i32, y: i32) {
        if !is_captured() {
            return;
        }
        let mut q = QUEUE.lock();
        if let Some(Input::Pos { x: px, y: py }) = q.last_mut() {
            *px = x;
            *py = y;
            return;
        }
        if q.len() < 512 {
            q.push(Input::Pos { x, y });
        }
    }

    /// Records an unscoped pointer position and queues it when UI input is captured.
    pub fn push_pos(x: i32, y: i32) {
        record_cursor_pos(x, y);
        push_pos_queued(x, y);
    }

    /// Records a monitor-tagged pointer position and queues it when UI input is captured
    /// on `monitor` (or unscoped).
    pub fn push_pos_on(monitor: usize, x: i32, y: i32) {
        record_cursor_pos_on(monitor, x, y);
        if accepts_input_from(monitor) {
            push_pos_queued(x, y);
        }
    }

    /// Enqueues a mouse button event while UI input is captured.
    pub fn push_button(left: bool, down: bool) {
        if !is_captured() {
            return;
        }
        let mut q = QUEUE.lock();
        if q.len() < 512 {
            q.push(Input::Button { left, down });
        }
    }

    /// Enqueues a vertical scroll wheel delta while UI input is captured.
    pub fn push_wheel(delta: f32) {
        if !is_captured() || delta == 0.0 {
            return;
        }
        let mut q = QUEUE.lock();
        if q.len() < 512 {
            q.push(Input::Wheel(delta));
        }
    }

    /// Clears all tracked key-down states.
    pub fn clear_keys() {
        for b in &KEYS_DOWN {
            b.store(false, Ordering::Release);
        }
    }
}

/// No-op layered overlay window shim on Unix.
pub mod window {
    use peerparty_gfx::raster::Canvas;

    /// Never made (`new` is None): on Linux, overlays go into the game's frames or the
    /// Vulkan compositor swap chain instead.
    pub struct Layered(());

    impl Layered {
        /// Always returns `None` on Unix.
        pub fn new() -> Option<Layered> {
            None
        }

        /// No-op on Unix.
        pub fn present(&mut self, _canvas: &Canvas, _x: i32, _y: i32, _dirty: &[[i32; 4]]) {}

        /// No-op on Unix.
        pub fn hide(&mut self) {}
    }
}

/// Stub Windows Game Bar module on Unix.
pub mod gamebar {
    use crate::rect::Rect;

    /// No-op placeholder for Windows Game Bar integration on Unix.
    #[derive(Default)]
    pub struct GameBar;

    impl GameBar {
        /// Creates a new stub [`GameBar`].
        pub fn new() -> GameBar {
            GameBar
        }

        /// Always returns `false` on Unix.
        pub fn open(&mut self, _area: Option<Rect>) -> bool {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::input;

    #[test]
    fn capture_monitor_scopes_pointer_and_keyboard_events() {
        let _guard = input::TEST_LOCK.lock();
        input::clear_keys();
        input::set_capture_monitor(None);
        assert!(input::accepts_input_from(0));
        assert!(input::accepts_input_from(1));

        input::set_capture_monitor(Some(1));
        assert!(!input::accepts_input_from(0));
        assert!(input::accepts_input_from(1));
        assert!(!input::accepts_input_from(2));

        // While Monitor 1 is captured, keys from Monitor 1 enter QUEUE and are consumed,
        // while keys from unblocked Monitor 0 still update KEYS_DOWN without leaking into QUEUE.
        input::capture(true);
        let _ = input::take();
        assert!(!input::is_captured_on(0));
        assert!(input::is_captured_on(1));
        assert!(!input::push_key_on(0, 0x1B, true)); // Esc on Monitor 0 must not close Monitor 1's ShellUi
        assert!(input::key_down(0x1B));
        assert!(!input::allow_global_key_poll());
        assert!(!input::global_esc_down());
        assert!(input::push_key_on(1, 0x0D, true)); // Enter on Monitor 1 feeds ShellUi
        assert!(input::push_key_on(1, 0x0D, false));
        assert!(!input::push_key_on(0, 0x1B, false));
        assert!(!input::key_down(0x1B));
        assert_eq!(
            input::take(),
            vec![
                input::Input::Key {
                    vk: 0x0D,
                    down: true
                },
                input::Input::Key {
                    vk: 0x0D,
                    down: false
                },
            ]
        );

        // Turning capture off resets the target monitor back to unscoped.
        input::capture(false);
        assert!(input::accepts_input_from(0));
        assert!(input::accepts_input_from(1));
        assert!(!input::is_captured_on(0));
        assert!(!input::is_captured_on(1));
    }

    #[test]
    fn push_pos_coalesces_consecutive_positions() {
        let _guard = input::TEST_LOCK.lock();
        input::capture(true);
        let _ = input::take();
        input::push_pos(100, 200);
        input::push_pos(150, 260);
        input::push_button(true, true);
        input::push_pos(180, 290);
        let evs = input::take();
        input::capture(false);
        assert_eq!(
            evs,
            vec![
                input::Input::Pos { x: 150, y: 260 },
                input::Input::Button {
                    left: true,
                    down: true
                },
                input::Input::Pos { x: 180, y: 290 },
            ]
        );
        assert_eq!(input::last_cursor_pos(), Some((180, 290)));
    }

    #[test]
    fn record_cursor_pos_tracks_position_even_when_uncaptured() {
        let _guard = input::TEST_LOCK.lock();
        input::capture(false);
        input::record_cursor_pos(2240, 540);
        assert_eq!(input::last_cursor_pos(), Some((2240, 540)));
        // Negative coordinates (e.g. secondary monitor left/above Monitor 0) must round-trip cleanly.
        input::record_cursor_pos(-640, -120);
        assert_eq!(input::last_cursor_pos(), Some((-640, -120)));
    }

    #[test]
    fn last_cursor_pos_on_isolates_monitors_with_overlapping_mixed_dpi_bounds() {
        let _guard = input::TEST_LOCK.lock();
        input::capture(false);
        input::clear_last_cursor();
        // Mixed-DPI Wayland: monitor 0 (4K @ 200%, x=0, w=3840) and monitor 1 (1080p @ 100%,
        // x=1920, w=1920) overlap in [1920, 3840). A pointer at (2500, 400) on monitor 0 must
        // only match monitor 0, not monitor 1.
        input::record_cursor_pos_on(0, 2500, 400);
        assert_eq!(input::last_cursor_pos_on(0), Some((2500, 400)));
        assert_eq!(input::last_cursor_pos_on(1), None);
        assert_eq!(input::last_cursor_pos(), Some((2500, 400)));

        // Motion on monitor 1 does not clobber monitor 0's last recorded position.
        input::record_cursor_pos_on(1, 2100, 300);
        assert_eq!(input::last_cursor_pos_on(0), Some((2500, 400)));
        assert_eq!(input::last_cursor_pos_on(1), Some((2100, 300)));
        assert_eq!(input::last_cursor_pos(), Some((2100, 300)));

        // Unscoped positions remain visible to any monitor.
        input::record_cursor_pos(640, 360);
        assert_eq!(input::last_cursor_pos_on(0), Some((640, 360)));
        assert_eq!(input::last_cursor_pos_on(1), Some((640, 360)));
    }

    #[test]
    fn push_pos_on_ignores_non_captured_monitor_in_queue() {
        let _guard = input::TEST_LOCK.lock();
        input::set_capture_monitor(Some(1));
        input::capture(true);
        let _ = input::take();

        input::push_pos_on(1, 300, 400);
        input::push_pos_on(0, 999, 888);
        let evs = input::take();
        input::capture(false);

        assert_eq!(evs, vec![input::Input::Pos { x: 300, y: 400 }]);
    }
}
