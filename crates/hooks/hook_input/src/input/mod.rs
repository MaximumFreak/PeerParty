//! Virtual and blocked input layer for the game process.
//!
//! Replaces the older `padblock` module with a unified `Policy` queried by every input
//! API hook:
//! - `Policy::PassThrough`: zero overhead; calls go straight to Windows/driver.
//! - `Policy::BlockAll`: overlay is open (or copy has `InputAssignment::None`); physical
//!   controllers read at rest so the game doesn't react behind the overlay, and raw-input
//!   mouse reports are held (the launcher's mouse hook doesn't stop the relative motion),
//!   key presses too (a second barrier: Windows drops a low-level keyboard hook that is slow).
//! - `Policy::Virtual(InputSnapshot)`: multi-instance split-screen; each copy sees only
//!   its assigned virtual controller / keyboard / mouse from the session host's
//!   `InputHeader` shared memory (`shm.rs`). Where the copy's controller can be reached
//!   as it is, it is: XInput's calls for the copy's first controller go to the real slot
//!   it is (state, vibration, capabilities, battery, keystrokes), and reads of its own
//!   HID device (direct, Raw Input, DirectInput) go through untouched (`device.rs`). A
//!   pane sees one controller: the other players' aren't there for it (a HID one can't
//!   be opened and reads as unplugged, Raw Input doesn't list it and holds its reports
//!   back, one Windows.Gaming.Input gamepad carries the copy's controller and the rest
//!   read at rest). The virtual pad answers the rest (another API, or a controller the
//!   hook can't reach as it is). A key or mouse button let go still reaches a copy that
//!   lost the keyboard and mouse while it was down (`releases_only`).
//!
//! APIs covered:
//! - XInput (`xinput1_4`, `xinput1_3`, `xinput9_1_0`, `xinputuap`): `XInputGetState`,
//!   `XInputGetStateEx`, `XInputGetKeystroke`, vibration, capabilities, battery, and the
//!   headset's sound devices (`XInputGetAudioDeviceIds`, `XInputGetDSoundAudioDeviceGuids`).
//! - DirectInput 8 (`dinput.rs`), winmm's joysticks (`joy.rs`).
//! - Raw Input + Win32 KBM: `GetRawInputData`, `GetRawInputBuffer` (32-bit games too),
//!   `GetRawInputDeviceList`, `GetRawInputDeviceInfo`, `GetAsyncKeyState`, `GetCursorPos`.
//! - Windows.Gaming.Input (`wgi.rs`), GameInput (`gameinput.rs`), direct HID (`hid.rs`).
//! - Steam Input (`steam/lan.rs` asks `input::steam_input_held`).
//!
//! Nothing here calls into an input DLL under the loader lock (the hook's start, a load
//! notification): what's hooked by export goes in then, and what needs the DLL's own
//! objects (GameInput's) waits for a thread.
//!
//! Compatibility: `PEERPARTY_SKIP=padblock` continues to disable this layer alongside
//! `PEERPARTY_SKIP=input`.

/// One `extern "system"` function per slot, each calling `$inner` with its slot index.
macro_rules! slot_fn {
    ($ty:ty, $i:literal, $inner:ident, ($($a:ident: $t:ty),*) -> $r:ty) => {{
        $crate::sys::ffi::ffi_fn! {
            unsafe extern "system" fn f($($a: $t),*) -> $r {
                $inner($i, $($a),*)
            }
        }
        f as $ty
    }};
}

macro_rules! per_slot {
    ($ty:ty, [$($i:literal),*], $inner:ident, $sig:tt -> $r:ty) => {
        [$(slot_fn!($ty, $i, $inner, $sig -> $r)),*]
    };
}

mod audio;
mod cursor;
mod device;
mod dinput;
mod events;
mod gameinput;
mod joy;

pub use audio::unfiltered as audio_unfiltered;
pub use cursor::{
    begin_synth_setcursor, cursor_suppressed, end_synth_setcursor, observe_thread_cursor,
    on_forwarded_mouse_move,
};
pub use device::{opened_a, opened_w, refuse_open_a, refuse_open_w};
pub use events::{DeviceChange, audio_loaded, devices_changed, hidden, log_summary, module_loaded};
#[cfg(test)]
use events::{classify_seat_change, pad0_unasked, take_held, take_reached};
pub(crate) mod hid;
mod kbm;
mod raw;
mod seat;
mod shm;
mod state;
#[cfg(test)]
mod tests;
mod wgi;
mod xinput;
mod xinput_prime;

pub use kbm::{FocusGainGuard, suppress_focus_click_buttons};
use kbm::{cursor_pos, real_cursor_pos, remember_cursor};
use raw::call_real_raw_device_info_w;
use seat::{seat_or_nothing, seat_stamp};
pub(in crate::input) use seat::{seat_status, topology};
pub use seat::{steam_input_held, steam_input_visible};
use xinput::{
    in_xinput, note_own_hid_read, own_hid_read, pad_of_xinput, real_xinput, real_xinput_vibrate,
};

use peerparty_base::sync::traced::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Once, OnceLock};

use peerparty_protocol::input_shm::{
    INPUT_FLAG_CLAIM_PRESS, INPUT_FLAG_PAD_HELD, INPUT_FLAG_PAD_STANDBY, InputMode, InputSnapshot,
    MOUSE_LEFT, MOUSE_MIDDLE, MOUSE_RIGHT, MOUSE_X1, MOUSE_X2, VirtualPad,
};
use windows_sys::Win32::Foundation::POINT;

use crate::log;
use crate::overlay::{self, pads_held_back};
use crate::sys::detour::{Armed, DetourSlot};
use crate::sys::hook::with_lock;
use crate::sys::lock_order::{LockLevel, OrderedGuard, lock_ordered};

use kbm::hook_kbm;
use raw::{RawDevice, hook_raw_input};
use seat::{BLOCK_WAIT, SEAT, SeatStatus, set_seat_status, sync_seat_from_shm, virtual_policy};
use state::GLOBALS;
#[cfg(test)]
use state::SessionLifecycle;
use xinput::{hook_xinput, reset_xinput_shm_fallback};

/// What the input hooks do on the current call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[expect(
    clippy::large_enum_variant,
    reason = "Copy value returned on every input hook call without heap allocation"
)]
pub enum Policy {
    PassThrough,
    BlockAll,
    Virtual(InputSnapshot),
}

/// Into the log the first time a split-screen copy's game reads controllers `what` way.
pub(super) fn first_use(flag: &AtomicBool, what: &str) {
    first_use_with(flag, || what.to_string());
}

/// `first_use` with the words made only that first time (not on every call).
pub(super) fn first_use_with(flag: &AtomicBool, what: impl FnOnce() -> String) {
    if !flag.load(Ordering::Relaxed) && !flag.swap(true, Ordering::Relaxed) {
        log!("input: the game reads {}", what());
    }
}

/// Optional test override accessor backed by `STATE.test_policy` so unit tests can
/// exercise `BlockAll` / `Virtual` without mutating global overlay or SHM state.
#[cfg(test)]
pub(super) fn test_policy() -> &'static Mutex<Option<Policy>> {
    &STATE.test_policy
}

/// Current input policy. Fast path when the overlay is closed and no input SHM is
/// attached: two relaxed/acquire atomic loads, zero locks.
pub fn policy() -> Policy {
    #[cfg(test)]
    if let Some(p) = *STATE.test_policy.lock() {
        return p;
    }
    if pads_held_back() {
        sync_seat_from_shm(true);
        xinput::stop_all_rumble();
        return Policy::BlockAll;
    }
    if shm::attached()
        && let Some(snap) = shm::read()
    {
        return match snap.mode {
            InputMode::PassThrough => {
                set_seat_status(SeatStatus::Unknown);
                Policy::PassThrough
            }
            InputMode::BlockAll => {
                xinput::stop_all_rumble();
                Policy::BlockAll
            }
            InputMode::Virtual => virtual_policy(snap),
        };
    }
    Policy::PassThrough
}

/// `policy()` for controllers: a copy of a split-screen session of several, before its
/// input block is there (the launcher sends it once the copy connects), has none yet.
/// Read through, the real XInput would show it every controller on the PC: a game that
/// looks once at start-up (SDL does) keeps the one it found, then can't open it once the
/// block says it isn't this copy's, and never looks again.
fn pad_policy() -> Policy {
    if shm::attached() || !crate::window::focus_spoofed() {
        return policy();
    }
    let waited = STATE
        .first_pad_query
        .get_or_init(std::time::Instant::now)
        .elapsed();
    if waited >= BLOCK_WAIT {
        if !STATE.told_wait_expired.swap(true, Ordering::Relaxed) {
            log!(
                "input: this split-screen copy's input block still hasn't arrived after {} s: keeping controllers isolated so copies don't cross-talk",
                BLOCK_WAIT.as_secs()
            );
        }
    } else if !STATE.told_waiting_for_shm.swap(true, Ordering::Relaxed) {
        log!(
            "input: the game asks for controllers before this copy's input block came: it has none until then (not the PC's every controller)"
        );
    }
    Policy::Virtual(InputSnapshot {
        mode: InputMode::Virtual,
        ..Default::default()
    })
}

fn skipped() -> bool {
    crate::net::skip("padblock") || crate::net::skip("input")
}

type GetState = unsafe extern "system" fn(u32, *mut u8) -> u32;
type GetKeystroke = unsafe extern "system" fn(u32, u32, *mut u8) -> u32;
type SetState = unsafe extern "system" fn(u32, *mut u8) -> u32;
type GetCapabilities = unsafe extern "system" fn(u32, u32, *mut u8) -> u32;
type GetCapabilitiesEx = unsafe extern "system" fn(u32, u32, u32, *mut u8) -> u32;
type XInputEnableFn = unsafe extern "system" fn(i32);
type GetBattery = unsafe extern "system" fn(u32, u8, *mut u8) -> u32;
type GetRawInputData = unsafe extern "system" fn(isize, u32, *mut u8, *mut u32, u32) -> u32;
type GetRawInputBuffer = unsafe extern "system" fn(*mut u8, *mut u32, u32) -> u32;
type GetRawInputDeviceList = unsafe extern "system" fn(*mut RawDevice, *mut u32, u32) -> u32;
type GetRawInputDeviceInfo = unsafe extern "system" fn(isize, u32, *mut u8, *mut u32) -> u32;
type GetAudioDeviceIds =
    unsafe extern "system" fn(u32, *mut u16, *mut u32, *mut u16, *mut u32) -> u32;
type GetDSoundGuids = unsafe extern "system" fn(u32, *mut [u8; 16], *mut [u8; 16]) -> u32;
type GetAsyncKeyStateFn = unsafe extern "system" fn(i32) -> i16;
type GetKeyStateFn = unsafe extern "system" fn(i32) -> i16;
type GetKeyboardStateFn = unsafe extern "system" fn(*mut u8) -> i32;
type GetCursorPosFn = unsafe extern "system" fn(*mut POINT) -> i32;
type SendInputFn = unsafe extern "system" fn(u32, *const u8, i32) -> u32;

/// Each hooked function gets a slot of its own (its own detour function, so a call
/// always goes on to the function it came from), kept for the life of the process.
pub(super) struct Slots<T: retour::Function, const N: usize> {
    addrs: Mutex<[usize; N]>,
    hooks: [DetourSlot<T>; N],
}

impl<T: retour::Function, const N: usize> Slots<T, N> {
    pub(super) const fn new() -> Self {
        Slots {
            addrs: Mutex::new("input.slots.addrs", [0; N]),
            hooks: [const { DetourSlot::new() }; N],
        }
    }
}

/// Acquires a top-level non-nested `hook_input` state mutex under [`LockLevel::Input`],
/// catching same-level reentrancy, lock-order inversions, and callouts under lock in debug
/// and test builds with zero overhead in release builds.
#[track_caller]
#[inline]
pub(super) fn lock_state<'a, L: crate::sys::Lockable + ?Sized>(
    m: &'a L,
    name: &'static str,
) -> OrderedGuard<L::Guard<'a>> {
    lock_ordered(m, LockLevel::Input, name)
}

/// Updates the set of `Shift+<vk>` overlay hotkeys PeerParty is claiming for this game.
pub fn set_overlay_hotkeys(vks: &[u32]) {
    GLOBALS.overlay_hotkeys.set(vks);
}

#[inline]
pub(super) fn has_overlay_hotkeys() -> bool {
    GLOBALS.overlay_hotkeys.has_any()
}

#[inline]
pub(super) fn is_overlay_hotkey(vk: u32) -> bool {
    GLOBALS.overlay_hotkeys.is_claimed(vk)
}

#[inline]
pub(super) fn real_shift_down() -> bool {
    GLOBALS
        .detours
        .kbm
        .async_key
        .get()
        // SAFETY: `h` is the hooked `GetAsyncKeyState` detour; calling it with `VK_SHIFT` (`0x10`) is always valid.
        .is_some_and(|h| (unsafe { h.call(0x10) } as u16 & 0x8000) != 0)
}

#[inline]
pub(super) fn suppress_key_state_hotkey(vkey: i32, shift_down: impl FnOnce() -> bool) -> bool {
    u32::try_from(vkey).is_ok_and(is_overlay_hotkey) && shift_down()
}

/// Returns true if a `RIM_TYPEKEYBOARD` Raw Input report (`vk`, `is_break`) should be
/// dropped because it belongs to a claimed `Shift+<vk>` overlay hotkey (press or release).
pub(super) fn suppress_raw_keyboard_hotkey(
    vk: u16,
    is_break: bool,
    shift_down: impl FnOnce() -> bool,
) -> bool {
    GLOBALS
        .overlay_hotkeys
        .suppress_raw(vk, is_break, shift_down)
}

const VK_LWIN: u32 = 0x5B;
const VK_RWIN: u32 = 0x5C;

/// Pure helper: whether a `WM_(SYS)KEYDOWN`/`WM_(SYS)KEYUP` message carries a Windows key
/// (`VK_LWIN` / `VK_RWIN`) that should be filtered in a contained pane so frameworks that
/// minimize or deactivate fullscreen windows on Windows-key presses cannot hide a pane.
pub(super) fn is_contained_win_key_msg(msg: u32, wparam: usize, contained: bool) -> bool {
    const WM_KEYDOWN: u32 = 0x0100;
    const WM_KEYUP: u32 = 0x0101;
    const WM_SYSKEYDOWN: u32 = 0x0104;
    const WM_SYSKEYUP: u32 = 0x0105;
    contained
        && matches!(msg, WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP)
        && matches!((wparam & 0xFF) as u32, VK_LWIN | VK_RWIN)
}

/// Returns true if a dispatched `WM_KEYDOWN`/`WM_KEYUP` message should be suppressed
/// before `DispatchMessage` hands it to `WndProc` (including in-process overlay hooks).
pub fn should_suppress_key_msg(msg: u32, wparam: usize) -> bool {
    if is_contained_win_key_msg(
        msg,
        wparam,
        shm::attached() || crate::window::focus_spoofed(),
    ) {
        return true;
    }
    GLOBALS
        .overlay_hotkeys
        .suppress_msg(msg, wparam, real_shift_down)
}

const XINPUT_GUIDE_BIT: u16 = 0x0400;
const XINPUT_SHM_FALLBACK_MS: u64 = 50;

/// Consolidated lifecycle, pre-SHM wait logging, and last-notified seat state for `input`.
///
/// # Lock ordering
/// `last_notified_seat` is a leaf mutex never nested with `SEAT.pads` or any other lock.
/// `install`, `installed`, `first_pad_query`, and the log-once flags are lock-free.
pub(super) struct InputModState {
    install: Once,
    pub(super) installed: AtomicBool,
    first_pad_query: OnceLock<std::time::Instant>,
    told_wait_expired: AtomicBool,
    told_waiting_for_shm: AtomicBool,
    /// Per-port seat state `(connected, slot_plus_one, hid_key)` as of the last
    /// `devices_changed` notification, separate from `SEAT` which `policy()` may update
    /// before the IPC arrives.
    pub(super) last_notified_seat:
        Mutex<[(bool, u32, u64); peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE]>,
    #[cfg(test)]
    test_policy: Mutex<Option<Policy>>,
}

impl InputModState {
    const fn new() -> Self {
        Self {
            install: Once::new(),
            installed: AtomicBool::new(false),
            first_pad_query: OnceLock::new(),
            told_wait_expired: AtomicBool::new(false),
            told_waiting_for_shm: AtomicBool::new(false),
            last_notified_seat: Mutex::new(
                "input.last_notified_seat",
                [(false, 0, 0); peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE],
            ),
            #[cfg(test)]
            test_policy: Mutex::new("input.test_policy", None),
        }
    }
}

pub(super) static STATE: InputModState = InputModState::new();

const XINPUT: [&str; 6] = [
    "xinput1_4.dll",
    "xinput1_3.dll",
    "xinput9_1_0.dll",
    "xinputuap.dll",
    "xinput1_2.dll",
    "xinput1_1.dll",
];
const ERROR_DEVICE_NOT_CONNECTED: u32 = 1167;

/// Loads `PEERPARTY_INPUT_SHM` at start-up (for split-screen instances) and installs input
/// hooks immediately if a virtual input block is configured.
pub fn init_from_env() {
    if skipped() {
        return;
    }
    let outcome = shm::init_from_env();
    if matches!(outcome, shm::AttachOutcome::AttachedNew { .. }) {
        cursor::on_shm_attached();
    }
    GLOBALS
        .session
        .on_attach(outcome, reset_transient_components, install);
}

/// Attaches a virtual input SHM block announced by the host via `HostMsg::InputShm`.
/// The split-screen session's window, from the input block (0: none).
pub fn compositor_hwnd() -> u64 {
    shm::compositor_hwnd()
}

/// Attaches a named virtual input shared-memory block and installs hooks if not skipped.
pub fn attach_shm(name: &str) {
    if skipped() {
        return;
    }
    let outcome = shm::attach(name);
    if matches!(outcome, shm::AttachOutcome::AttachedNew { .. }) {
        cursor::on_shm_attached();
    }
    GLOBALS
        .session
        .on_attach(outcome, reset_transient_components, install);
}

/// Resets all transient per-opening and per-session input state across `hook_input`:
/// held/reached counters, overlay-hotkey suppression latches, virtual KBM down/toggle
/// tracking, seat opening-replay state, XInput SHM-fallback/standby latches, cloaked
/// Raw Input standby handle & HID anchor, and backend held-report caches.
pub fn reset_transient_state() {
    GLOBALS.session.bump_epoch();
    reset_transient_components();
}

fn reset_transient_components() {
    GLOBALS.overlay_hold.reset_transient();
    GLOBALS.overlay_hotkeys.reset_suppressed();
    kbm::KBM_STATE.reset_transient();
    cursor::reset_anchor_base();
    SEAT.reset_transient();
    xinput::stop_all_rumble();
    reset_xinput_shm_fallback();
    GLOBALS.xinput.reset_transient();
    device::set_standby_anchor(None);
    GLOBALS.raw_counters.clear_standby_handle();
    if STATE.installed.load(Ordering::Relaxed) {
        dinput::hidden();
        wgi::hidden();
        gameinput::hidden();
        hid::hidden();
    }
}

/// Hooks input APIs loaded in the process (called when the overlay opens or an input SHM
/// block is attached, which for a split-screen copy is the hook's own start, under the
/// loader lock).
pub fn install() {
    if skipped() {
        return;
    }
    STATE.install.call_once(|| {
        seat::register_xinput_callbacks(xinput::stop_all_rumble, reset_xinput_shm_fallback);
        let mut n = 0;
        for dll in XINPUT {
            n += hook_xinput(dll);
        }
        n += hook_raw_input();
        n += hook_kbm();
        // By export: their objects come to the hooks as the game makes them.
        n += dinput::module_loaded();
        n += joy::module_loaded();
        for dll in ["gameinput.dll", "gameinputredist.dll"] {
            if module(dll).is_some() {
                gameinput::module_loaded(dll);
            }
        }
        n += hid::install();
        STATE.installed.store(true, Ordering::Relaxed);
        log!("input: {n} input entry points hooked{}", if crate::watch::in_loader() { " (at start: GameInput's object methods and Windows.Gaming.Input's on a thread once the loader lock is free)" } else { "" });
        if shm::attached() {
            // A split-screen copy's CreateFile keeps other players' controllers from it
            // (device.rs `refuse_open`): the file hooks go in even when it has no saves
            // of its own. Off this thread: it may hold the loader lock.
            let _ = std::thread::Builder::new()
                .name("peerparty-input".into())
                .spawn(crate::saves::arm_now)
                .inspect_err(|e| log!("input: spawn (saves) failed: {e}"));
        }
        // Hook RoGetActivationFactory early so WGI gamepads are intercepted synchronously.
        wgi::hook_factory();
    });
    // WGI's methods are found via a connected pad (retried on open); GameInput's objects
    // must not be created under the loader lock (startup waits on threads).
    if crate::watch::in_loader() {
        let _ = std::thread::Builder::new()
            .name("peerparty-input".into())
            .spawn(install_objects)
            .inspect_err(|e| log!("input: spawn (objects) failed: {e}"));
    } else {
        install_objects();
    }
}

/// The hooks found through an input DLL's own objects.
pub(super) fn install_objects() {
    let n = wgi::install() + gameinput::install();
    if n > 0 {
        log!("input: {n} more input entry points hooked");
    }
}

pub(super) fn module(name: &str) -> Option<windows_sys::Win32::Foundation::HMODULE> {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    // SAFETY: `wide` is a valid NUL-terminated UTF-16 module name string.
    let m = unsafe { GetModuleHandleW(wide.as_ptr()) };
    (!m.is_null()).then_some(m)
}

pub(super) fn proc_addr(
    m: windows_sys::Win32::Foundation::HMODULE,
    name: *const u8,
) -> Option<usize> {
    use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
    // SAFETY: `m` is a valid loaded module handle and `name` is a NUL-terminated ASCII export name or ordinal.
    unsafe { GetProcAddress(m, name) }.map(|f| f as usize)
}

/// Detours `addr` once (by address: several names can share one function), with the
/// first free slot's detour function.
fn arm_slot<T, const N: usize>(
    slots: &'static Slots<T, N>,
    addr: usize,
    detours: [T; N],
    label: &str,
    before_enable: impl FnOnce(usize),
) -> Option<usize>
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    with_lock(|| {
        let mut addrs = slots.addrs.lock();
        if addrs.contains(&addr) {
            return None;
        }
        let Some(i) = addrs.iter().position(|a| *a == 0) else {
            log!("input {label}: no slot left");
            return None;
        };
        // SAFETY: `addr` was resolved as a function entry matching signature `T`.
        let target: T = unsafe { T::from_ptr(addr as *const ()) };
        let &detour = detours.get(i)?;
        let hook_slot = slots.hooks.get(i)?;
        let set_addr = |addrs: &mut [usize; N], val: usize| {
            if let Some(a) = addrs.get_mut(i) {
                *a = val;
            }
        };
        // SAFETY: `target` and `detour` share ABI signature `T` and detour slot `i` is unused.
        match unsafe { crate::sys::detour::create(target, detour) } {
            Ok(h) => {
                if hook_slot.as_once_lock().set(h).is_err() {
                    set_addr(&mut addrs, usize::MAX);
                    return None;
                }
                let Some(hook) = hook_slot.get() else {
                    set_addr(&mut addrs, usize::MAX);
                    return None;
                };
                before_enable(i);
                if crate::sys::detour::defer_enable(addr, hook, "input", label) {
                    set_addr(&mut addrs, addr);
                    return Some(i);
                }
                // SAFETY: `try_frozen` suspends other threads while patching `addr` with the initialized detour.
                match crate::sys::hook::try_frozen(addr, || unsafe { hook.enable() }) {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => {
                        log!("input {label}: {e}");
                        // The slot keeps this detour (a DetourSlot), so it can't be handed out again.
                        set_addr(&mut addrs, usize::MAX);
                        return None;
                    }
                    Err(_) => {
                        log!("input {label}: timed out freezing threads to enable detour");
                        set_addr(&mut addrs, usize::MAX);
                        return None;
                    }
                }
                set_addr(&mut addrs, addr);
                Some(i)
            }
            Err(e) => {
                log!("input {label} not hooked: {e}");
                None
            }
        }
    })
}

pub(super) fn arm<T, const N: usize>(
    slots: &'static Slots<T, N>,
    addr: usize,
    detours: [T; N],
    label: &str,
) -> usize
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    usize::from(arm_slot(slots, addr, detours, label, |_| {}).is_some())
}

pub(super) fn arm_detour<T>(slot: &DetourSlot<T>, addr: usize, detour: T, label: &str) -> usize
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    // SAFETY: Caller passes a resolved function or COM vtable entry address matching `T`.
    usize::from(unsafe { slot.try_arm_at(addr, detour, "input", label, true) } == Armed::Hooked)
}

/// The function at `i` of `obj`'s COM vtable.
pub(super) fn slot(obj: usize, i: usize) -> usize {
    // SAFETY: Caller passes a live COM interface pointer `obj` and a valid vtable slot index `i`.
    unsafe { *(*(obj as *const *const usize)).add(i) }
}

pub(super) use crate::sys::com::release;

/// Port `port`'s controller as a gamepad reads it now: a real XInput pad read in this
/// process (fresher than the session's copy of it), else the session's.
pub(super) fn own_pad_at(
    snap: &peerparty_protocol::input_shm::InputSnapshot,
    port: usize,
) -> Option<peerparty_protocol::input_shm::VirtualPad> {
    let vp = snap.pad_at(port).filter(|p| p.connected)?;
    Some(
        vp.xinput_slot
            .and_then(|k| real_xinput(k.into()).map(|s| pad_of_xinput(k, &s)))
            .unwrap_or(*vp),
    )
}

pub(super) const fn guid(a: u32, b: u16, c: u16, d: [u8; 8]) -> [u8; 16] {
    let (a, b, c) = (a.to_le_bytes(), b.to_le_bytes(), c.to_le_bytes());
    [
        a[0], a[1], a[2], a[3], b[0], b[1], c[0], c[1], d[0], d[1], d[2], d[3], d[4], d[5], d[6],
        d[7],
    ]
}
