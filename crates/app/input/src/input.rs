//! Keyboard and mouse while the overlay shows. Low-level keyboard and mouse hooks
//! (installed only while it shows, on a thread of their own so they always answer at
//! once) take every key press, click, wheel turn and mouse movement before any program
//! sees it, raw input and DirectInput included, and hand them to the overlay instead.
//! The game gets nothing until the overlay closes. The real cursor stays put; the overlay
//! draws its own and moves it by the mouse's movement.
//!
//! Left alone: the Windows keys, Alt+Tab, Ctrl+Alt+Del (which the hook can't see) and
//! the VK_GAMEPAD_* keys Windows makes from controllers for XAML apps (Game Bar).
//! The first two also close the overlay (the host sees the game lose the foreground).
//! So is the release of a key that was already down when the overlay opened (Shift of
//! Shift+Tab): taking it would leave Windows thinking the key is still held.
//!
//! A watchdog: the host's loop stamps a heartbeat every tick, and if it hasn't for 1.5 s
//! (stalled) the hooks stop taking input, so the PC never ends up without a keyboard and
//! mouse because of PeerParty.
//!
//! While the overlay is closed and the game in front, the keyboard hook alone stays in
//! (`watch_hotkeys`): it takes only the press of an opening hotkey (Shift held, one of
//! the keys that are on) and its release, so the game never sees Shift+Tab and the like
//! open its own menus as the overlay opens. Every other key goes on to the game.

use peerparty_base::sync::Mutex;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use windows_sys::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// Input event captured while the overlay is active.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Input {
    /// Keyboard press or release with virtual-key code `vk`.
    Key {
        /// Windows virtual-key code.
        vk: u32,
        /// `true` for key down, `false` for key up.
        down: bool,
    },
    /// Relative mouse movement delta.
    Move {
        /// Horizontal delta in pixels.
        dx: i32,
        /// Vertical delta in pixels.
        dy: i32,
    },
    /// Absolute screen cursor position (hardware-cursor mode).
    Pos {
        /// Screen X coordinate in pixels.
        x: i32,
        /// Screen Y coordinate in pixels.
        y: i32,
    },
    /// Primary or secondary mouse button transition.
    Button {
        /// `true` for left button, `false` for right button.
        left: bool,
        /// `true` for button down, `false` for button up.
        down: bool,
    },
    /// Mouse wheel scroll delta in notches.
    Wheel(f32),
}

/// Serializes tests that mutate process-global input hook state across crates.
pub static TEST_LOCK: Mutex<()> = Mutex::new(());

/// Consolidated, generation-stamped state for low-level overlay keyboard/mouse hooks
/// and local compositor `WM_*` fallback capture.
struct OverlayInputState {
    /// Monotonic generation stamped on capture (`0 -> 1` / `1 -> 0`) and local-fallback
    /// session boundary transitions.
    session_gen: AtomicU64,
    queue: Mutex<VecDeque<Input>>,
    thread: AtomicU32,
    on: AtomicBool,
    /// Monitor index receiving local compositor `WM_*` fallback input while global
    /// `WH_KEYBOARD_LL` / `WH_MOUSE_LL` capture is disabled to preserve pinned KB/M on
    /// another monitor (`usize::MAX` = disabled).
    local_fallback_mon: AtomicUsize,
    /// Left/right mouse buttons currently held through the local compositor `WM_*` fallback.
    local_buttons: [AtomicBool; 2],
    hw_cursor: AtomicBool,
    hw_bounds_set: AtomicBool,
    /// `[left, top, right, bottom]` bounds for hardware-cursor capture.
    hw_bounds: [AtomicI32; 4],
    /// `[x, y]` cursor anchor coordinates.
    anchor: [AtomicI32; 2],
    alt: AtomicBool,
    /// Keys whose press the hook took, by virtual-key code.
    taken: [AtomicBool; 256],
    /// Mouse buttons (left, right, middle, X1, X2) whose press the hook took: the release
    /// of one that was already down when the overlay opened goes on, or the game (and the
    /// session's raw input reader) would see it held for good.
    buttons_taken: [AtomicBool; 5],
    heartbeat: AtomicU64,
    /// Watching for the opening hotkeys (`watch_hotkeys`), and which keys they are.
    watching: AtomicBool,
    hotkeys: [AtomicBool; 256],
    /// Cached watched VK list to skip the 256-atomic write pass when unchanged.
    last_vks: Mutex<Vec<u32>>,
    /// The hotkey pressed while watching (its virtual-key code), until `take_hotkey`.
    hotkey_hit: AtomicU32,
    /// The host's thread, and whether a wake is already posted (one at a time: a mouse
    /// sends hundreds of moves a second).
    host: AtomicU32,
    woken: AtomicBool,
}

impl OverlayInputState {
    const fn new() -> Self {
        Self {
            session_gen: AtomicU64::new(0),
            queue: Mutex::new(VecDeque::new()),
            thread: AtomicU32::new(0),
            on: AtomicBool::new(false),
            local_fallback_mon: AtomicUsize::new(usize::MAX),
            local_buttons: [const { AtomicBool::new(false) }; 2],
            hw_cursor: AtomicBool::new(false),
            hw_bounds_set: AtomicBool::new(false),
            hw_bounds: [const { AtomicI32::new(0) }; 4],
            anchor: [const { AtomicI32::new(0) }; 2],
            alt: AtomicBool::new(false),
            taken: [const { AtomicBool::new(false) }; 256],
            buttons_taken: [const { AtomicBool::new(false) }; 5],
            heartbeat: AtomicU64::new(0),
            watching: AtomicBool::new(false),
            hotkeys: [const { AtomicBool::new(false) }; 256],
            last_vks: Mutex::new(Vec::new()),
            hotkey_hit: AtomicU32::new(0),
            host: AtomicU32::new(0),
            woken: AtomicBool::new(false),
        }
    }

    #[cfg(test)]
    fn session_gen(&self) -> u64 {
        self.session_gen.load(Ordering::Acquire)
    }

    fn set_hardware_cursor(&self, on: bool, bounds: Option<(i32, i32, i32, i32)>) {
        if on && let Some((l, t, r, b)) = bounds {
            self.hw_bounds[0].store(l, Ordering::Relaxed);
            self.hw_bounds[1].store(t, Ordering::Relaxed);
            self.hw_bounds[2].store(r, Ordering::Relaxed);
            self.hw_bounds[3].store(b, Ordering::Relaxed);
            self.hw_bounds_set.store(true, Ordering::Release);
        } else {
            self.hw_bounds_set.store(false, Ordering::Release);
        }
        self.hw_cursor.store(on, Ordering::Release);
    }

    fn set_local_fallback_monitor(&self, mon: Option<usize>) {
        let next = mon.unwrap_or(usize::MAX);
        let prev = self.local_fallback_mon.swap(next, Ordering::AcqRel);
        if prev != next {
            self.session_gen.fetch_add(1, Ordering::AcqRel);
            if !self.on.load(Ordering::Relaxed) {
                self.alt.store(false, Ordering::Relaxed);
                self.local_buttons[0].store(false, Ordering::Relaxed);
                self.local_buttons[1].store(false, Ordering::Relaxed);
                if next == usize::MAX {
                    self.queue.lock().clear();
                    self.woken.store(false, Ordering::Relaxed);
                }
            }
        }
    }

    fn local_fallback_monitor(&self) -> Option<usize> {
        if self.on.load(Ordering::Relaxed) {
            return None;
        }
        let m = self.local_fallback_mon.load(Ordering::Acquire);
        (m != usize::MAX).then_some(m)
    }

    fn allow_global_key_poll(&self) -> bool {
        self.local_fallback_monitor().is_none()
    }

    fn push(&self, i: Input) {
        let mut q = self.queue.lock();
        if q.len() < 4096 {
            q.push_back(i);
        }
        drop(q);
        self.wake();
    }

    fn wake(&self) {
        if !self.woken.swap(true, Ordering::Relaxed) {
            let host = self.host.load(Ordering::Relaxed);
            if host != 0 {
                // SAFETY: `host` is a thread ID captured from `GetCurrentThreadId` on the host thread.
                unsafe { PostThreadMessageW(host, WAKE, 0, 0) };
            }
        }
    }

    fn push_local_button(&self, left: bool, down: bool) {
        self.local_buttons[usize::from(!left)].store(down, Ordering::Relaxed);
        self.push(Input::Button { left, down });
    }

    fn local_buttons_held(&self) -> bool {
        self.local_buttons[0].load(Ordering::Relaxed)
            || self.local_buttons[1].load(Ordering::Relaxed)
    }

    fn release_local_state(&self) {
        if self.alt.swap(false, Ordering::Relaxed) {
            self.push(Input::Key {
                vk: VK_MENU,
                down: false,
            });
        }
        if self.local_buttons[0].swap(false, Ordering::Relaxed) {
            self.push(Input::Button {
                left: true,
                down: false,
            });
        }
        if self.local_buttons[1].swap(false, Ordering::Relaxed) {
            self.push(Input::Button {
                left: false,
                down: false,
            });
        }
    }

    fn push_local_key(&self, vk: u32, down: bool) {
        if matches!(vk, VK_MENU | VK_LMENU | VK_RMENU) {
            self.alt.store(down, Ordering::Relaxed);
            self.push(Input::Key { vk, down });
            return;
        }
        let system =
            matches!(vk, VK_LWIN | VK_RWIN) || (vk == VK_TAB && self.alt.load(Ordering::Relaxed));
        let gamepad_key = (VK_GAMEPAD_FIRST..=VK_GAMEPAD_LAST).contains(&vk);
        if !system && !gamepad_key {
            self.push(Input::Key { vk, down });
        }
    }

    /// Transitions global capture state (`false -> true` or `true -> false`), advancing
    /// `session_gen` on genuine transitions and clearing transient queue/cursor state on stop.
    /// Returns `true` if the capture state changed.
    fn transition_capture(&self, on: bool) -> bool {
        if !on {
            self.hw_cursor.store(false, Ordering::Release);
            self.hw_bounds_set.store(false, Ordering::Release);
        }
        if self.on.swap(on, Ordering::AcqRel) == on {
            return false;
        }
        self.session_gen.fetch_add(1, Ordering::AcqRel);
        if !on {
            self.queue.lock().clear();
            self.woken.store(false, Ordering::Relaxed);
        }
        true
    }

    /// Resets transient hook latches when installing the overlay mouse/keyboard hooks.
    fn reset_hook_latches(&self, anchor_x: i32, anchor_y: i32, clear_taken_keys: bool) {
        self.anchor[0].store(anchor_x, Ordering::Relaxed);
        self.anchor[1].store(anchor_y, Ordering::Relaxed);
        self.alt.store(false, Ordering::Relaxed);
        if clear_taken_keys {
            for t in &self.taken {
                t.store(false, Ordering::Relaxed);
            }
        }
        for b in &self.buttons_taken {
            b.store(false, Ordering::Relaxed);
        }
    }

    fn take(&self) -> Vec<Input> {
        self.woken.store(false, Ordering::Relaxed);
        self.queue.lock().drain(..).collect()
    }
}

static STATE: OverlayInputState = OverlayInputState::new();

/// The button a low-level mouse message is about (`buttons_taken`'s index), and
/// whether it went down.
fn mouse_button(msg: u32, data: u32) -> Option<(usize, bool)> {
    let x = if (data >> 16) & 0xffff == 2 { 4 } else { 3 };
    Some(match msg {
        WM_LBUTTONDOWN => (0, true),
        WM_LBUTTONUP => (0, false),
        WM_RBUTTONDOWN => (1, true),
        WM_RBUTTONUP => (1, false),
        WM_MBUTTONDOWN => (2, true),
        WM_MBUTTONUP => (2, false),
        WM_XBUTTONDOWN => (x, true),
        WM_XBUTTONUP => (x, false),
        _ => return None,
    })
}

const STALLED_MS: u64 = 1500;

fn now_ms() -> u64 {
    // SAFETY: `GetTickCount64` has no preconditions and is thread-safe.
    unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() }
}

/// The host is alive (called every tick).
pub fn heartbeat() {
    STATE.heartbeat.store(now_ms(), Ordering::Relaxed);
}

/// Whether input is being taken right now: capturing, and the host not stalled.
fn taking() -> bool {
    STATE.on.load(Ordering::Relaxed)
        && now_ms().saturating_sub(STATE.heartbeat.load(Ordering::Relaxed)) < STALLED_MS
}

const INSTALL: u32 = WM_APP + 1;
const REMOVE: u32 = WM_APP + 2;
/// The keyboard hook alone, for watching the hotkeys.
const INSTALL_KEYS: u32 = WM_APP + 4;
/// Posted to the host's thread when input arrives, to wake its wait at once.
const WAKE: u32 = WM_APP + 3;

/// Starts the hook thread (idle until `capture(true)`).
pub fn start() {
    // SAFETY: `GetCurrentThreadId` has no preconditions.
    let tid = unsafe { GetCurrentThreadId() };
    STATE.host.store(tid, Ordering::Relaxed);
    if STATE.thread.load(Ordering::Relaxed) != 0 {
        return;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("peerparty-input".into())
        .spawn(move || run(tx))
        .ok();
    if let Ok(id) = rx.recv() {
        STATE.thread.store(id, Ordering::Relaxed);
    }
}

/// Whether either Alt key is currently held while input capture is active.
pub fn alt_down() -> bool {
    STATE.alt.load(Ordering::Relaxed)
}

/// When `true` during `capture(true)`, mouse movement is passed through to Windows so the
/// OS hardware cursor moves with zero latency while absolute screen coordinates (`Input::Pos`)
/// are reported to the host. Mouse buttons and wheel are consumed inside `bounds` (monitor 0)
/// and passed through outside `bounds` so clicking another monitor focuses that app cleanly.
pub fn set_hardware_cursor(on: bool, bounds: Option<(i32, i32, i32, i32)>) {
    STATE.set_hardware_cursor(on, bounds);
}

/// Enables or disables local compositor `WM_*` fallback capture for monitor `mon` while
/// global `WH_KEYBOARD_LL` / `WH_MOUSE_LL` capture is suppressed to keep pinned KB/M on
/// another monitor alive via Raw Input.
pub fn set_local_fallback_monitor(mon: Option<usize>) {
    STATE.set_local_fallback_monitor(mon);
}

/// Returns the monitor index currently receiving local `WM_*` fallback input, or `None`
/// whenever global low-level hook capture is active or fallback is disabled.
pub fn local_fallback_monitor() -> Option<usize> {
    STATE.local_fallback_monitor()
}

/// Whether global keyboard state may be polled via `GetAsyncKeyState` alongside the hook queue.
/// Disabled while local compositor `WM_*` fallback is active (pinned KB/M on another monitor)
/// so keys pressed on another monitor's keyboard never leak into `ShellUi`, `LayoutStudio`,
/// or a Compact Overlay.
pub fn allow_global_key_poll() -> bool {
    STATE.allow_global_key_poll()
}

/// Whether `Esc` should be polled globally via `GetAsyncKeyState` alongside the hook queue.
/// Disabled while local compositor `WM_*` fallback is active (pinned KB/M on another monitor)
/// so pressing `Esc` on another monitor's keyboard never dismisses `ShellUi` or `LayoutStudio`.
pub fn global_esc_down() -> bool {
    if !allow_global_key_poll() {
        return false;
    }
    // SAFETY: `GetAsyncKeyState` has no preconditions.
    let state = unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(0x1B) };
    state as u16 & 0x8000 != 0
}

/// Enqueues a mouse/wheel event from the compositor window's local `WM_*` fallback path.
pub fn push_local(i: Input) {
    STATE.push(i);
}

/// Enqueues a left/right mouse button transition from the local `WM_*` fallback path and
/// tracks held state so `ReleaseCapture` / `WM_CAPTURECHANGED` never leave a drag stuck.
pub fn push_local_button(left: bool, down: bool) {
    STATE.push_local_button(left, down);
}

/// Whether either left or right mouse button is currently held in the local `WM_*` fallback.
pub fn local_buttons_held() -> bool {
    STATE.local_buttons_held()
}

/// Releases any held Alt/mouse-button state in the local `WM_*` fallback (called on
/// `WM_CAPTURECHANGED`, `WM_CANCELMODE`, or `WM_KILLFOCUS`).
pub fn release_local_state() {
    STATE.release_local_state();
}

/// Enqueues a keyboard event from the compositor window's local `WM_*` fallback path,
/// matching the system/gamepad key filtering of the low-level keyboard hook while
/// forwarding Alt transitions so monitor-scoped UI consumers (`ShellUi`, `LayoutStudio`,
/// Compact Overlay) track Alt without global key polling.
pub fn push_local_key(vk: u32, down: bool) {
    STATE.push_local_key(vk, down);
}

/// Starts or stops taking keyboard and mouse input from everything else.
pub fn capture(on: bool) {
    heartbeat();
    if !STATE.transition_capture(on) {
        return;
    }
    let t = STATE.thread.load(Ordering::Relaxed);
    if t != 0 {
        // SAFETY: `t` is the hook thread's ID created by `start`.
        unsafe { PostThreadMessageW(t, if on { INSTALL } else { REMOVE }, 0, 0) };
    }
}

/// While the overlay is closed: take the opening hotkeys `vks` (with Shift) from the
/// game. Empty: stop watching.
pub fn watch_hotkeys(vks: &[u32]) {
    heartbeat();
    // Skip the 256-atomic write pass when the watched VK set hasn't changed since last tick.
    let changed = {
        let mut last = STATE.last_vks.lock();
        if last.as_slice() == vks {
            false
        } else {
            last.clear();
            last.extend_from_slice(vks);
            true
        }
    };
    if changed {
        for (i, h) in STATE.hotkeys.iter().enumerate() {
            h.store(vks.contains(&(i as u32)), Ordering::Relaxed);
        }
    }
    let on = !vks.is_empty();
    if STATE.watching.swap(on, Ordering::Relaxed) == on {
        return;
    }
    let t = STATE.thread.load(Ordering::Relaxed);
    if t != 0 {
        // SAFETY: `t` is the hook thread's ID created by `start`.
        unsafe { PostThreadMessageW(t, if on { INSTALL_KEYS } else { REMOVE }, 0, 0) };
    }
}

/// The opening hotkey pressed while watching, once.
pub fn take_hotkey() -> Option<u32> {
    Some(STATE.hotkey_hit.swap(0, Ordering::Relaxed)).filter(|&vk| vk != 0)
}

/// Whether `vk` is currently one of PeerParty's watched `Shift+<vk>` overlay hotkeys.
pub fn is_watched_hotkey(vk: u32) -> bool {
    usize::try_from(vk)
        .ok()
        .and_then(|i| STATE.hotkeys.get(i))
        .is_some_and(|h| h.load(Ordering::Relaxed))
}

/// Whether the hotkeys are being watched for right now (and the host isn't stalled).
fn watching() -> bool {
    STATE.watching.load(Ordering::Relaxed)
        && !STATE.on.load(Ordering::Relaxed)
        && now_ms().saturating_sub(STATE.heartbeat.load(Ordering::Relaxed)) < STALLED_MS
}

/// Input taken since the last call, oldest first.
pub fn take() -> Vec<Input> {
    STATE.take()
}

/// Whether input is waiting to be taken.
pub fn pending() -> bool {
    STATE.woken.load(Ordering::Relaxed)
}

fn run(tx: std::sync::mpsc::Sender<u32>) {
    // A message queue must exist before anyone posts to this thread.
    // SAFETY: `MSG` is a plain Win32 POD struct where all-zeroes is valid.
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    // SAFETY: `msg` is a valid mutable `MSG` pointer; `PM_NOREMOVE` ensures a queue exists.
    unsafe { PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE) };
    // SAFETY: `GetCurrentThreadId` has no preconditions.
    let tid = unsafe { GetCurrentThreadId() };
    let _ = tx.send(tid);
    // SAFETY: Null retrieves the current executable module handle.
    let module = unsafe { GetModuleHandleW(std::ptr::null()) };
    let (mut kb, mut mouse): (HHOOK, HHOOK) = (std::ptr::null_mut(), std::ptr::null_mut());
    loop {
        // SAFETY: `msg` is a valid mutable `MSG` pointer for this thread's message queue.
        let gm = unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) };
        if gm <= 0 {
            break;
        }
        match msg.message {
            INSTALL if kb.is_null() => {
                let mut p = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
                // SAFETY: `p` is a valid mutable `POINT` output buffer.
                unsafe { GetCursorPos(&mut p) };
                STATE.reset_hook_latches(p.x, p.y, true);
                // SAFETY: `keyboard` has the `HOOKPROC` ABI and `module` is valid for process lifetime.
                kb = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard), module, 0) };
                // SAFETY: `mouse_proc` has the `HOOKPROC` ABI and `module` is valid for process lifetime.
                mouse = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), module, 0) };
            }
            // The overlay opened while the hotkeys were watched: the mouse too.
            INSTALL if mouse.is_null() => {
                let mut p = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
                // SAFETY: `p` is a valid mutable `POINT` output buffer.
                unsafe { GetCursorPos(&mut p) };
                // Alt is only followed while the overlay takes keys: a release missed
                // while it was closed (Alt+Tab away) mustn't leave it held.
                STATE.reset_hook_latches(p.x, p.y, false);
                // SAFETY: `mouse_proc` has the `HOOKPROC` ABI and `module` is valid for process lifetime.
                mouse = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), module, 0) };
            }
            INSTALL_KEYS if kb.is_null() => {
                // SAFETY: `keyboard` has the `HOOKPROC` ABI and `module` is valid for process lifetime.
                kb = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard), module, 0) };
            }
            REMOVE => {
                // The keyboard hook stays while either still needs it.
                let keys_wanted =
                    STATE.on.load(Ordering::Relaxed) || STATE.watching.load(Ordering::Relaxed);
                if !kb.is_null() && !keys_wanted {
                    // SAFETY: `kb` is a non-null hook handle returned by `SetWindowsHookExW` on this thread.
                    unsafe { UnhookWindowsHookEx(kb) };
                    kb = std::ptr::null_mut();
                }
                if !mouse.is_null() && !STATE.on.load(Ordering::Relaxed) {
                    // SAFETY: `mouse` is a non-null hook handle returned by `SetWindowsHookExW` on this thread.
                    unsafe { UnhookWindowsHookEx(mouse) };
                    mouse = std::ptr::null_mut();
                }
            }
            _ => {
                // SAFETY: `msg` was populated by `GetMessageW` on this thread.
                unsafe {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
    }
}

const VK_TAB: u32 = 0x09;
const VK_MENU: u32 = 0x12;
const VK_LMENU: u32 = 0xA4;
const VK_RMENU: u32 = 0xA5;
const VK_LWIN: u32 = 0x5B;
const VK_RWIN: u32 = 0x5C;
/// VK_GAMEPAD_A .. VK_GAMEPAD_RIGHT_THUMBSTICK_LEFT.
const VK_GAMEPAD_FIRST: u32 = 0xC3;
const VK_GAMEPAD_LAST: u32 = 0xDA;

unsafe extern "system" fn keyboard(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: Hook callback forwards Windows-supplied `(code, w, l)` and guards unwinding across FFI.
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        keyboard_inner(code, w, l)
    }));
    res.unwrap_or_else(|_| {
        // SAFETY: Passing through to the next hook with the original arguments is valid.
        unsafe { CallNextHookEx(std::ptr::null_mut(), code, w, l) }
    })
}

unsafe fn keyboard_inner(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && watching() {
        // SAFETY: For `WH_KEYBOARD_LL` with `code == HC_ACTION`, Windows guarantees `l` points to `KBDLLHOOKSTRUCT`.
        let k = unsafe { &*(l as *const KBDLLHOOKSTRUCT) };
        let down = matches!(w as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
        let vk = k.vkCode & 0xFF;
        // SAFETY: `GetAsyncKeyState` has no preconditions.
        let shift_state =
            unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(0x10) };
        let shift = shift_state as u16 & 0x8000 != 0;
        if down && shift && STATE.hotkeys[vk as usize].load(Ordering::Relaxed) {
            STATE.taken[vk as usize].store(true, Ordering::Relaxed);
            STATE.hotkey_hit.store(vk, Ordering::Relaxed);
            STATE.wake();
            return 1;
        }
        // The release of a key taken (here, or while the overlay was open).
        if !down && STATE.taken[vk as usize].swap(false, Ordering::Relaxed) {
            return 1;
        }
    }
    if code == HC_ACTION as i32 && taking() {
        // SAFETY: For `WH_KEYBOARD_LL` with `code == HC_ACTION`, Windows guarantees `l` points to `KBDLLHOOKSTRUCT`.
        let k = unsafe { &*(l as *const KBDLLHOOKSTRUCT) };
        let down = matches!(w as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
        let vk = k.vkCode;
        if matches!(vk, VK_MENU | VK_LMENU | VK_RMENU) {
            STATE.alt.store(down, Ordering::Relaxed);
        }
        let system =
            matches!(vk, VK_LWIN | VK_RWIN) || (vk == VK_TAB && STATE.alt.load(Ordering::Relaxed));
        let alt_key = matches!(vk, VK_MENU | VK_LMENU | VK_RMENU);
        // Controllers as keys (VK_GAMEPAD_*), which Windows sends to XAML apps such as
        // Game Bar to move around with: the overlay reads controllers itself, and
        // taking these left Game Bar deaf to the controller over an open overlay.
        let gamepad_key = (VK_GAMEPAD_FIRST..=VK_GAMEPAD_LAST).contains(&vk);
        if !system && !alt_key && !gamepad_key {
            STATE.push(Input::Key { vk, down });
            let taken = &STATE.taken[(vk & 0xFF) as usize];
            if down {
                taken.store(true, Ordering::Relaxed);
                return 1;
            }
            if taken.swap(false, Ordering::Relaxed) {
                return 1;
            }
        }
    }
    // SAFETY: Passing through to the next hook with the original arguments is valid.
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, w, l) }
}

unsafe extern "system" fn mouse_proc(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: Hook callback forwards Windows-supplied `(code, w, l)` and guards unwinding across FFI.
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        mouse_proc_inner(code, w, l)
    }));
    res.unwrap_or_else(|_| {
        // SAFETY: Passing through to the next hook with the original arguments is valid.
        unsafe { CallNextHookEx(std::ptr::null_mut(), code, w, l) }
    })
}

unsafe fn mouse_proc_inner(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && taking() {
        // SAFETY: For `WH_MOUSE_LL` with `code == HC_ACTION`, Windows guarantees `l` points to `MSLLHOOKSTRUCT`.
        let m = unsafe { &*(l as *const MSLLHOOKSTRUCT) };
        let hw = STATE.hw_cursor.load(Ordering::Acquire);
        if w as u32 == WM_MOUSEMOVE && hw {
            STATE.anchor[0].store(m.pt.x, Ordering::Relaxed);
            STATE.anchor[1].store(m.pt.y, Ordering::Relaxed);
            STATE.push(Input::Pos {
                x: m.pt.x,
                y: m.pt.y,
            });
            // SAFETY: Passing through to the next hook with the original arguments is valid.
            return unsafe { CallNextHookEx(std::ptr::null_mut(), code, w, l) };
        }
        if hw && STATE.hw_bounds_set.load(Ordering::Acquire) {
            let inside = m.pt.x >= STATE.hw_bounds[0].load(Ordering::Relaxed)
                && m.pt.x < STATE.hw_bounds[2].load(Ordering::Relaxed)
                && m.pt.y >= STATE.hw_bounds[1].load(Ordering::Relaxed)
                && m.pt.y < STATE.hw_bounds[3].load(Ordering::Relaxed);
            if !inside {
                // Keep releasing buttons that were pressed inside monitor 0 so drag releases
                // outside the monitor still reach the shell cleanly; pass fresh clicks/wheel
                // outside monitor 0 through to Windows so other-monitor apps work normally.
                let release_taken = mouse_button(w as u32, m.mouseData).is_some_and(|(b, down)| {
                    !down && STATE.buttons_taken[b].load(Ordering::Relaxed)
                });
                if !release_taken {
                    // SAFETY: Passing through to the next hook with the original arguments is valid.
                    return unsafe { CallNextHookEx(std::ptr::null_mut(), code, w, l) };
                }
            }
        }
        if let Some((b, down)) = mouse_button(w as u32, m.mouseData) {
            if down {
                STATE.buttons_taken[b].store(true, Ordering::Relaxed);
            } else if !STATE.buttons_taken[b].swap(false, Ordering::Relaxed) {
                // Down before the overlay opened: its release isn't the overlay's.
                // SAFETY: Passing through to the next hook with the original arguments is valid.
                return unsafe { CallNextHookEx(std::ptr::null_mut(), code, w, l) };
            }
        }
        match w as u32 {
            WM_MOUSEMOVE => {
                let dx = m.pt.x - STATE.anchor[0].load(Ordering::Relaxed);
                let dy = m.pt.y - STATE.anchor[1].load(Ordering::Relaxed);
                if dx != 0 || dy != 0 {
                    STATE.push(Input::Move { dx, dy });
                }
            }
            WM_LBUTTONDOWN => STATE.push(Input::Button {
                left: true,
                down: true,
            }),
            WM_LBUTTONUP => STATE.push(Input::Button {
                left: true,
                down: false,
            }),
            WM_RBUTTONDOWN => STATE.push(Input::Button {
                left: false,
                down: true,
            }),
            WM_RBUTTONUP => STATE.push(Input::Button {
                left: false,
                down: false,
            }),
            WM_MOUSEWHEEL => {
                let delta = (m.mouseData >> 16) as u16 as i16;
                STATE.push(Input::Wheel(delta as f32 / 120.0));
            }
            _ => {}
        }
        return 1;
    }
    // SAFETY: Passing through to the next hook with the original arguments is valid.
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, w, l) }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct InputGuard {
        _lock: std::sync::MutexGuard<'static, ()>,
        prev_on: bool,
        prev_mon: usize,
    }

    impl Drop for InputGuard {
        fn drop(&mut self) {
            STATE.on.store(false, Ordering::Release);
            set_local_fallback_monitor((self.prev_mon != usize::MAX).then_some(self.prev_mon));
            STATE.on.store(self.prev_on, Ordering::Release);
        }
    }

    #[test]
    fn overlay_input_state_isolated_lifecycle_transitions_without_global_lock() {
        let st = OverlayInputState::new();
        assert_eq!(st.session_gen(), 0);
        assert!(st.allow_global_key_poll());

        // Local fallback boundary advances session_gen and clears stale transient state.
        st.set_local_fallback_monitor(Some(0));
        assert_eq!(st.session_gen(), 1);
        assert_eq!(st.local_fallback_monitor(), Some(0));
        assert!(!st.allow_global_key_poll());

        st.push_local_key(VK_MENU, true);
        st.push_local_button(true, true);
        assert!(st.alt.load(Ordering::Relaxed));
        assert!(st.local_buttons_held());

        // Idempotent re-set to the same monitor preserves live local state & generation.
        st.set_local_fallback_monitor(Some(0));
        assert_eq!(st.session_gen(), 1);
        assert!(st.alt.load(Ordering::Relaxed));
        assert!(st.local_buttons_held());

        // Disabling fallback advances generation and clears alt, local buttons, and queue.
        st.set_local_fallback_monitor(None);
        assert_eq!(st.session_gen(), 2);
        assert!(!st.alt.load(Ordering::Relaxed));
        assert!(!st.local_buttons_held());
        assert!(st.take().is_empty());

        // Capture start (0 -> 1) and stop (1 -> 0) advance generation; repeated calls are no-ops.
        assert!(st.transition_capture(true));
        assert_eq!(st.session_gen(), 3);
        assert!(!st.transition_capture(true));
        assert_eq!(st.session_gen(), 3);

        st.push(Input::Move { dx: 5, dy: -3 });
        st.set_hardware_cursor(true, Some((0, 0, 1920, 1080)));
        assert!(st.transition_capture(false));
        assert_eq!(st.session_gen(), 4);
        assert!(!st.hw_cursor.load(Ordering::Acquire));
        assert!(!st.hw_bounds_set.load(Ordering::Acquire));
        assert!(st.take().is_empty());
        assert!(!st.transition_capture(false));
        assert_eq!(st.session_gen(), 4);
    }

    #[test]
    fn global_esc_down_is_disabled_during_local_fallback_monitor() {
        let _guard = InputGuard {
            _lock: TEST_LOCK.lock(),
            prev_on: STATE.on.swap(false, Ordering::AcqRel),
            prev_mon: STATE.local_fallback_mon.load(Ordering::Acquire),
        };

        set_local_fallback_monitor(None);
        assert!(allow_global_key_poll());

        set_local_fallback_monitor(Some(0));
        assert_eq!(local_fallback_monitor(), Some(0));
        assert!(!allow_global_key_poll());
        assert!(!global_esc_down());

        // Global capture (`on = true`) takes precedence over local fallback.
        STATE.on.store(true, Ordering::Release);
        assert_eq!(local_fallback_monitor(), None);
        assert!(allow_global_key_poll());
    }
}
