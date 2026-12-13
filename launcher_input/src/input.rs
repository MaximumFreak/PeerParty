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
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicUsize, Ordering};

use windows_sys::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Input {
    Key { vk: u32, down: bool },
    Move { dx: i32, dy: i32 },
    Pos { x: i32, y: i32 },
    Button { left: bool, down: bool },
    Wheel(f32),
}

static QUEUE: Mutex<VecDeque<Input>> = Mutex::new(VecDeque::new());
static THREAD: AtomicU32 = AtomicU32::new(0);
static ON: AtomicBool = AtomicBool::new(false);
/// Monitor index receiving local compositor `WM_*` fallback input while global
/// `WH_KEYBOARD_LL` / `WH_MOUSE_LL` capture is disabled to preserve pinned KB/M on
/// another monitor (`usize::MAX` = disabled).
static LOCAL_FALLBACK_MON: AtomicUsize = AtomicUsize::new(usize::MAX);
/// Left/right mouse buttons currently held through the local compositor `WM_*` fallback.
static LOCAL_BUTTONS: [AtomicBool; 2] = [const { AtomicBool::new(false) }; 2];
/// Serializes tests that mutate process-global input hook state across crates.
pub static TEST_LOCK: Mutex<()> = Mutex::new(());
static HW_CURSOR: AtomicBool = AtomicBool::new(false);
static HW_BOUNDS_SET: AtomicBool = AtomicBool::new(false);
static HW_BOUNDS_L: AtomicI32 = AtomicI32::new(0);
static HW_BOUNDS_T: AtomicI32 = AtomicI32::new(0);
static HW_BOUNDS_R: AtomicI32 = AtomicI32::new(0);
static HW_BOUNDS_B: AtomicI32 = AtomicI32::new(0);
static ANCHOR_X: AtomicI32 = AtomicI32::new(0);
static ANCHOR_Y: AtomicI32 = AtomicI32::new(0);
static ALT: AtomicBool = AtomicBool::new(false);
/// Keys whose press the hook took, by virtual-key code.
static TAKEN: [AtomicBool; 256] = [const { AtomicBool::new(false) }; 256];
/// Mouse buttons (left, right, middle, X1, X2) whose press the hook took: the release
/// of one that was already down when the overlay opened goes on, or the game (and the
/// session's raw input reader) would see it held for good.
static BUTTONS_TAKEN: [AtomicBool; 5] = [const { AtomicBool::new(false) }; 5];

/// The button a low-level mouse message is about (`BUTTONS_TAKEN`'s index), and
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
static HEARTBEAT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Watching for the opening hotkeys (`watch_hotkeys`), and which keys they are.
static WATCHING: AtomicBool = AtomicBool::new(false);
static HOTKEYS: [AtomicBool; 256] = [const { AtomicBool::new(false) }; 256];
/// The hotkey pressed while watching (its virtual-key code), until `take_hotkey`.
static HOTKEY_HIT: AtomicU32 = AtomicU32::new(0);
const STALLED_MS: u64 = 1500;

fn now_ms() -> u64 {
    unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() }
}

/// The host is alive (called every tick).
pub fn heartbeat() {
    HEARTBEAT.store(now_ms(), Ordering::Relaxed);
}

/// Whether input is being taken right now: capturing, and the host not stalled.
fn taking() -> bool {
    ON.load(Ordering::Relaxed)
        && now_ms().saturating_sub(HEARTBEAT.load(Ordering::Relaxed)) < STALLED_MS
}

const INSTALL: u32 = WM_APP + 1;
const REMOVE: u32 = WM_APP + 2;
/// The keyboard hook alone, for watching the hotkeys.
const INSTALL_KEYS: u32 = WM_APP + 4;
/// Posted to the host's thread when input arrives, to wake its wait at once.
const WAKE: u32 = WM_APP + 3;
/// The host's thread, and whether a wake is already posted (one at a time: a mouse
/// sends hundreds of moves a second).
static HOST: AtomicU32 = AtomicU32::new(0);
static WOKEN: AtomicBool = AtomicBool::new(false);

/// Starts the hook thread (idle until `capture(true)`).
pub fn start() {
    HOST.store(unsafe { GetCurrentThreadId() }, Ordering::Relaxed);
    if THREAD.load(Ordering::Relaxed) != 0 {
        return;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("peerparty-input".into())
        .spawn(move || run(tx))
        .ok();
    if let Ok(id) = rx.recv() {
        THREAD.store(id, Ordering::Relaxed);
    }
}

/// Whether either Alt key is currently held while input capture is active.
pub fn alt_down() -> bool {
    ALT.load(Ordering::Relaxed)
}

/// When `true` during `capture(true)`, mouse movement is passed through to Windows so the
/// OS hardware cursor moves with zero latency while absolute screen coordinates (`Input::Pos`)
/// are reported to the host. Mouse buttons and wheel are consumed inside `bounds` (monitor 0)
/// and passed through outside `bounds` so clicking another monitor focuses that app cleanly.
pub fn set_hardware_cursor(on: bool, bounds: Option<(i32, i32, i32, i32)>) {
    if on && let Some((l, t, r, b)) = bounds {
        HW_BOUNDS_L.store(l, Ordering::Relaxed);
        HW_BOUNDS_T.store(t, Ordering::Relaxed);
        HW_BOUNDS_R.store(r, Ordering::Relaxed);
        HW_BOUNDS_B.store(b, Ordering::Relaxed);
        HW_BOUNDS_SET.store(true, Ordering::Release);
    } else {
        HW_BOUNDS_SET.store(false, Ordering::Release);
    }
    HW_CURSOR.store(on, Ordering::Release);
}

/// Enables or disables local compositor `WM_*` fallback capture for monitor `mon` while
/// global `WH_KEYBOARD_LL` / `WH_MOUSE_LL` capture is suppressed to keep pinned KB/M on
/// another monitor alive via Raw Input.
pub fn set_local_fallback_monitor(mon: Option<usize>) {
    let next = mon.unwrap_or(usize::MAX);
    let prev = LOCAL_FALLBACK_MON.swap(next, Ordering::AcqRel);
    if prev != next && !ON.load(Ordering::Relaxed) {
        ALT.store(false, Ordering::Relaxed);
        LOCAL_BUTTONS[0].store(false, Ordering::Relaxed);
        LOCAL_BUTTONS[1].store(false, Ordering::Relaxed);
        if next == usize::MAX {
            QUEUE.lock().clear();
        }
    }
}

/// Returns the monitor index currently receiving local `WM_*` fallback input, or `None`
/// whenever global low-level hook capture is active or fallback is disabled.
pub fn local_fallback_monitor() -> Option<usize> {
    if ON.load(Ordering::Relaxed) {
        return None;
    }
    let m = LOCAL_FALLBACK_MON.load(Ordering::Acquire);
    (m != usize::MAX).then_some(m)
}

/// Whether global keyboard state may be polled via `GetAsyncKeyState` alongside the hook queue.
/// Disabled while local compositor `WM_*` fallback is active (pinned KB/M on another monitor)
/// so keys pressed on another monitor's keyboard never leak into `ShellUi`, `LayoutStudio`,
/// or a Compact Overlay.
pub fn allow_global_key_poll() -> bool {
    local_fallback_monitor().is_none()
}

/// Whether `Esc` should be polled globally via `GetAsyncKeyState` alongside the hook queue.
/// Disabled while local compositor `WM_*` fallback is active (pinned KB/M on another monitor)
/// so pressing `Esc` on another monitor's keyboard never dismisses `ShellUi` or `LayoutStudio`.
pub fn global_esc_down() -> bool {
    allow_global_key_poll()
        && (unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(0x1B) }
            as u16
            & 0x8000
            != 0)
}

/// Enqueues a mouse/wheel event from the compositor window's local `WM_*` fallback path.
pub fn push_local(i: Input) {
    push(i);
}

/// Enqueues a left/right mouse button transition from the local `WM_*` fallback path and
/// tracks held state so `ReleaseCapture` / `WM_CAPTURECHANGED` never leave a drag stuck.
pub fn push_local_button(left: bool, down: bool) {
    LOCAL_BUTTONS[usize::from(!left)].store(down, Ordering::Relaxed);
    push(Input::Button { left, down });
}

/// Whether either left or right mouse button is currently held in the local `WM_*` fallback.
pub fn local_buttons_held() -> bool {
    LOCAL_BUTTONS[0].load(Ordering::Relaxed) || LOCAL_BUTTONS[1].load(Ordering::Relaxed)
}

/// Releases any held Alt/mouse-button state in the local `WM_*` fallback (called on
/// `WM_CAPTURECHANGED`, `WM_CANCELMODE`, or `WM_KILLFOCUS`).
pub fn release_local_state() {
    if ALT.swap(false, Ordering::Relaxed) {
        push(Input::Key {
            vk: VK_MENU,
            down: false,
        });
    }
    if LOCAL_BUTTONS[0].swap(false, Ordering::Relaxed) {
        push(Input::Button {
            left: true,
            down: false,
        });
    }
    if LOCAL_BUTTONS[1].swap(false, Ordering::Relaxed) {
        push(Input::Button {
            left: false,
            down: false,
        });
    }
}

/// Enqueues a keyboard event from the compositor window's local `WM_*` fallback path,
/// matching the system/gamepad key filtering of the low-level keyboard hook while
/// forwarding Alt transitions so monitor-scoped UI consumers (`ShellUi`, `LayoutStudio`,
/// Compact Overlay) track Alt without global key polling.
pub fn push_local_key(vk: u32, down: bool) {
    if matches!(vk, VK_MENU | VK_LMENU | VK_RMENU) {
        ALT.store(down, Ordering::Relaxed);
        push(Input::Key { vk, down });
        return;
    }
    let system = matches!(vk, VK_LWIN | VK_RWIN) || (vk == VK_TAB && ALT.load(Ordering::Relaxed));
    let gamepad_key = (VK_GAMEPAD_FIRST..=VK_GAMEPAD_LAST).contains(&vk);
    if !system && !gamepad_key {
        push(Input::Key { vk, down });
    }
}

/// Starts or stops taking keyboard and mouse input from everything else.
pub fn capture(on: bool) {
    heartbeat();
    if !on {
        HW_CURSOR.store(false, Ordering::Release);
        HW_BOUNDS_SET.store(false, Ordering::Release);
    }
    if ON.swap(on, Ordering::Relaxed) == on {
        return;
    }
    let t = THREAD.load(Ordering::Relaxed);
    if t != 0 {
        unsafe { PostThreadMessageW(t, if on { INSTALL } else { REMOVE }, 0, 0) };
    }
    if !on {
        QUEUE.lock().clear();
    }
}

/// While the overlay is closed: take the opening hotkeys `vks` (with Shift) from the
/// game. Empty: stop watching.
pub fn watch_hotkeys(vks: &[u32]) {
    heartbeat();
    // Skip the 256-atomic write pass when the watched VK set hasn't changed since last tick.
    static LAST_VKS: Mutex<Vec<u32>> = Mutex::new(Vec::new());
    let changed = {
        let mut last = LAST_VKS.lock();
        if last.as_slice() == vks {
            false
        } else {
            last.clear();
            last.extend_from_slice(vks);
            true
        }
    };
    if changed {
        for (i, h) in HOTKEYS.iter().enumerate() {
            h.store(vks.contains(&(i as u32)), Ordering::Relaxed);
        }
    }
    let on = !vks.is_empty();
    if WATCHING.swap(on, Ordering::Relaxed) == on {
        return;
    }
    let t = THREAD.load(Ordering::Relaxed);
    if t != 0 {
        unsafe { PostThreadMessageW(t, if on { INSTALL_KEYS } else { REMOVE }, 0, 0) };
    }
}

/// The opening hotkey pressed while watching, once.
pub fn take_hotkey() -> Option<u32> {
    Some(HOTKEY_HIT.swap(0, Ordering::Relaxed)).filter(|&vk| vk != 0)
}

/// Whether `vk` is currently one of PeerParty's watched `Shift+<vk>` overlay hotkeys.
pub fn is_watched_hotkey(vk: u32) -> bool {
    usize::try_from(vk)
        .ok()
        .and_then(|i| HOTKEYS.get(i))
        .is_some_and(|h| h.load(Ordering::Relaxed))
}

/// Whether the hotkeys are being watched for right now (and the host isn't stalled).
fn watching() -> bool {
    WATCHING.load(Ordering::Relaxed)
        && !ON.load(Ordering::Relaxed)
        && now_ms().saturating_sub(HEARTBEAT.load(Ordering::Relaxed)) < STALLED_MS
}

/// Input taken since the last call, oldest first.
pub fn take() -> Vec<Input> {
    WOKEN.store(false, Ordering::Relaxed);
    QUEUE.lock().drain(..).collect()
}

/// Whether input is waiting to be taken.
pub fn pending() -> bool {
    WOKEN.load(Ordering::Relaxed)
}

fn push(i: Input) {
    let mut q = QUEUE.lock();
    if q.len() < 4096 {
        q.push_back(i);
    }
    drop(q);
    wake();
}

/// Wakes the host's wait (once until it takes what came).
fn wake() {
    if !WOKEN.swap(true, Ordering::Relaxed) {
        let host = HOST.load(Ordering::Relaxed);
        if host != 0 {
            unsafe { PostThreadMessageW(host, WAKE, 0, 0) };
        }
    }
}

fn run(tx: std::sync::mpsc::Sender<u32>) {
    // A message queue must exist before anyone posts to this thread.
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    unsafe { PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE) };
    let _ = tx.send(unsafe { GetCurrentThreadId() });
    let module = unsafe { GetModuleHandleW(std::ptr::null()) };
    let (mut kb, mut mouse): (HHOOK, HHOOK) = (std::ptr::null_mut(), std::ptr::null_mut());
    while unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) } > 0 {
        match msg.message {
            INSTALL if kb.is_null() => {
                let mut p = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
                unsafe { GetCursorPos(&mut p) };
                ANCHOR_X.store(p.x, Ordering::Relaxed);
                ANCHOR_Y.store(p.y, Ordering::Relaxed);
                ALT.store(false, Ordering::Relaxed);
                for t in &TAKEN {
                    t.store(false, Ordering::Relaxed);
                }
                for b in &BUTTONS_TAKEN {
                    b.store(false, Ordering::Relaxed);
                }
                kb = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard), module, 0) };
                mouse = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), module, 0) };
            }
            // The overlay opened while the hotkeys were watched: the mouse too.
            INSTALL if mouse.is_null() => {
                let mut p = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
                unsafe { GetCursorPos(&mut p) };
                ANCHOR_X.store(p.x, Ordering::Relaxed);
                ANCHOR_Y.store(p.y, Ordering::Relaxed);
                // Alt is only followed while the overlay takes keys: a release missed
                // while it was closed (Alt+Tab away) mustn't leave it held.
                ALT.store(false, Ordering::Relaxed);
                for b in &BUTTONS_TAKEN {
                    b.store(false, Ordering::Relaxed);
                }
                mouse = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), module, 0) };
            }
            INSTALL_KEYS if kb.is_null() => {
                kb = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard), module, 0) };
            }
            REMOVE => {
                // The keyboard hook stays while either still needs it.
                let keys_wanted = ON.load(Ordering::Relaxed) || WATCHING.load(Ordering::Relaxed);
                if !kb.is_null() && !keys_wanted {
                    unsafe { UnhookWindowsHookEx(kb) };
                    kb = std::ptr::null_mut();
                }
                if !mouse.is_null() && !ON.load(Ordering::Relaxed) {
                    unsafe { UnhookWindowsHookEx(mouse) };
                    mouse = std::ptr::null_mut();
                }
            }
            _ => unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            },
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
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        keyboard_inner(code, w, l)
    }))
    .unwrap_or_else(|_| unsafe { CallNextHookEx(std::ptr::null_mut(), code, w, l) })
}

unsafe fn keyboard_inner(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && watching() {
        let k = unsafe { &*(l as *const KBDLLHOOKSTRUCT) };
        let down = matches!(w as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
        let vk = k.vkCode & 0xFF;
        let shift =
            unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(0x10) }
                as u16
                & 0x8000
                != 0;
        if down && shift && HOTKEYS[vk as usize].load(Ordering::Relaxed) {
            TAKEN[vk as usize].store(true, Ordering::Relaxed);
            HOTKEY_HIT.store(vk, Ordering::Relaxed);
            wake();
            return 1;
        }
        // The release of a key taken (here, or while the overlay was open).
        if !down && TAKEN[vk as usize].swap(false, Ordering::Relaxed) {
            return 1;
        }
    }
    if code == HC_ACTION as i32 && taking() {
        let k = unsafe { &*(l as *const KBDLLHOOKSTRUCT) };
        let down = matches!(w as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
        let vk = k.vkCode;
        if matches!(vk, VK_MENU | VK_LMENU | VK_RMENU) {
            ALT.store(down, Ordering::Relaxed);
        }
        let system =
            matches!(vk, VK_LWIN | VK_RWIN) || (vk == VK_TAB && ALT.load(Ordering::Relaxed));
        let alt_key = matches!(vk, VK_MENU | VK_LMENU | VK_RMENU);
        // Controllers as keys (VK_GAMEPAD_*), which Windows sends to XAML apps such as
        // Game Bar to move around with: the overlay reads controllers itself, and
        // taking these left Game Bar deaf to the controller over an open overlay.
        let gamepad_key = (VK_GAMEPAD_FIRST..=VK_GAMEPAD_LAST).contains(&vk);
        if !system && !alt_key && !gamepad_key {
            push(Input::Key { vk, down });
            let taken = &TAKEN[(vk & 0xFF) as usize];
            if down {
                taken.store(true, Ordering::Relaxed);
                return 1;
            }
            if taken.swap(false, Ordering::Relaxed) {
                return 1;
            }
        }
    }
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, w, l) }
}

unsafe extern "system" fn mouse_proc(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        mouse_proc_inner(code, w, l)
    }))
    .unwrap_or_else(|_| unsafe { CallNextHookEx(std::ptr::null_mut(), code, w, l) })
}

unsafe fn mouse_proc_inner(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && taking() {
        let m = unsafe { &*(l as *const MSLLHOOKSTRUCT) };
        let hw = HW_CURSOR.load(Ordering::Acquire);
        if w as u32 == WM_MOUSEMOVE && hw {
            ANCHOR_X.store(m.pt.x, Ordering::Relaxed);
            ANCHOR_Y.store(m.pt.y, Ordering::Relaxed);
            push(Input::Pos {
                x: m.pt.x,
                y: m.pt.y,
            });
            return unsafe { CallNextHookEx(std::ptr::null_mut(), code, w, l) };
        }
        if hw && HW_BOUNDS_SET.load(Ordering::Acquire) {
            let inside = m.pt.x >= HW_BOUNDS_L.load(Ordering::Relaxed)
                && m.pt.x < HW_BOUNDS_R.load(Ordering::Relaxed)
                && m.pt.y >= HW_BOUNDS_T.load(Ordering::Relaxed)
                && m.pt.y < HW_BOUNDS_B.load(Ordering::Relaxed);
            if !inside {
                // Keep releasing buttons that were pressed inside monitor 0 so drag releases
                // outside the monitor still reach the shell cleanly; pass fresh clicks/wheel
                // outside monitor 0 through to Windows so other-monitor apps work normally.
                let release_taken = mouse_button(w as u32, m.mouseData)
                    .is_some_and(|(b, down)| !down && BUTTONS_TAKEN[b].load(Ordering::Relaxed));
                if !release_taken {
                    return unsafe { CallNextHookEx(std::ptr::null_mut(), code, w, l) };
                }
            }
        }
        if let Some((b, down)) = mouse_button(w as u32, m.mouseData) {
            if down {
                BUTTONS_TAKEN[b].store(true, Ordering::Relaxed);
            } else if !BUTTONS_TAKEN[b].swap(false, Ordering::Relaxed) {
                // Down before the overlay opened: its release isn't the overlay's.
                return unsafe { CallNextHookEx(std::ptr::null_mut(), code, w, l) };
            }
        }
        match w as u32 {
            WM_MOUSEMOVE => {
                let dx = m.pt.x - ANCHOR_X.load(Ordering::Relaxed);
                let dy = m.pt.y - ANCHOR_Y.load(Ordering::Relaxed);
                if dx != 0 || dy != 0 {
                    push(Input::Move { dx, dy });
                }
            }
            WM_LBUTTONDOWN => push(Input::Button {
                left: true,
                down: true,
            }),
            WM_LBUTTONUP => push(Input::Button {
                left: true,
                down: false,
            }),
            WM_RBUTTONDOWN => push(Input::Button {
                left: false,
                down: true,
            }),
            WM_RBUTTONUP => push(Input::Button {
                left: false,
                down: false,
            }),
            WM_MOUSEWHEEL => {
                let delta = (m.mouseData >> 16) as u16 as i16;
                push(Input::Wheel(delta as f32 / 120.0));
            }
            _ => {}
        }
        return 1;
    }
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
            ON.store(false, Ordering::Release);
            set_local_fallback_monitor((self.prev_mon != usize::MAX).then_some(self.prev_mon));
            ON.store(self.prev_on, Ordering::Release);
        }
    }

    #[test]
    fn global_esc_down_is_disabled_during_local_fallback_monitor() {
        let _guard = InputGuard {
            _lock: TEST_LOCK.lock(),
            prev_on: ON.swap(false, Ordering::AcqRel),
            prev_mon: LOCAL_FALLBACK_MON.load(Ordering::Acquire),
        };

        set_local_fallback_monitor(None);
        assert!(allow_global_key_poll());

        set_local_fallback_monitor(Some(0));
        assert_eq!(local_fallback_monitor(), Some(0));
        assert!(!allow_global_key_poll());
        assert!(!global_esc_down());

        // Global capture (`ON = true`) takes precedence over local fallback.
        ON.store(true, Ordering::Release);
        assert_eq!(local_fallback_monitor(), None);
        assert!(allow_global_key_poll());
    }
}
