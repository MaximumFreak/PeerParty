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
        unsafe extern "system" fn f($($a: $t),*) -> $r {
            $crate::sys::ffi::catch_ffi($crate::sys::ffi::FfiDefault::ffi_default(), || $inner($i, $($a),*))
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
mod gameinput;
mod joy;

pub use audio::unfiltered as audio_unfiltered;
pub use cursor::{
    begin_synth_setcursor, cursor_suppressed, end_synth_setcursor, observe_thread_cursor,
    on_forwarded_mouse_move,
};
pub use device::{opened_a, opened_w, refuse_open_a, refuse_open_w};
pub(crate) mod hid;
mod kbm;
mod raw;
mod seat;
mod shm;
#[cfg(test)]
mod tests;
mod wgi;
mod xinput;

#[allow(unused_imports)]
pub(crate) use kbm::virtual_async_key_state;
pub use kbm::{FocusGainGuard, suppress_focus_click_buttons};
use kbm::{cursor_pos, real_cursor_pos, remember_cursor};
use raw::real_raw_device_info_w;
#[allow(unused_imports)]
pub(crate) use raw::spoof_raw_foreground;
use seat::{seat_or_nothing, seat_stamp, topology};
pub use seat::{steam_input_held, steam_input_visible};
use xinput::{
    in_xinput, note_own_hid_read, own_hid_read, pad_of_xinput, real_xinput, real_xinput_vibrate,
};
#[allow(unused_imports)]
pub(crate) use xinput::{pack_xinput_state, virtual_capabilities};

use peerparty_core::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Once, OnceLock};

use peerparty_protocol::input_shm::{
    INPUT_FLAG_CLAIM_PRESS, INPUT_FLAG_PAD_HELD, INPUT_FLAG_PAD_STANDBY, InputMode, InputSnapshot,
    MOUSE_LEFT, MOUSE_MIDDLE, MOUSE_RIGHT, MOUSE_X1, MOUSE_X2, VirtualPad,
};
use retour::GenericDetour;
use windows_sys::Win32::Foundation::POINT;

use crate::log;
use crate::overlay::{self, pads_held_back};
use crate::sys::hook::with_lock;

use kbm::hook_kbm;
use raw::{RawDevice, hook_raw_input};
use seat::{
    BLOCK_WAIT, SEAT_AT_MS, SEAT_KEY, SEAT_PADS, SEAT_SLOT, SeatStatus, seat_status,
    set_seat_status, since_start_ms, sync_seat_from_shm, virtual_policy,
};
use xinput::{OWN_HID_READ, hook_xinput, reset_xinput_shm_fallback};

/// What the input hooks do on the current call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)]
pub enum Policy {
    PassThrough,
    BlockAll,
    Virtual(InputSnapshot),
}

/// Each way of reading controllers a split-screen copy's game used, told once in its log
/// (`first_use`): which one a pane's stray input came through.
pub(super) static USED_XINPUT: AtomicBool = AtomicBool::new(false);
pub(super) static USED_RAW_HID: AtomicBool = AtomicBool::new(false);
pub(super) static USED_RAW_BUFFER: AtomicBool = AtomicBool::new(false);
pub(super) static USED_DINPUT: AtomicBool = AtomicBool::new(false);
pub(super) static USED_WGI: AtomicBool = AtomicBool::new(false);
pub(super) static USED_WGI_RAW: AtomicBool = AtomicBool::new(false);
pub(super) static USED_GAMEINPUT: AtomicBool = AtomicBool::new(false);
pub(super) static USED_WINMM: AtomicBool = AtomicBool::new(false);
pub(super) static USED_WGI_OTHER: AtomicBool = AtomicBool::new(false);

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

/// Optional test override so unit tests can exercise `BlockAll` / `Virtual` without
/// mutating global overlay or SHM state.
#[cfg(test)]
static TEST_POLICY: Mutex<Option<Policy>> = Mutex::new(None);

/// Current input policy. Fast path when the overlay is closed and no input SHM is
/// attached: two relaxed/acquire atomic loads, zero locks.
pub fn policy() -> Policy {
    #[cfg(test)]
    if let Some(p) = *TEST_POLICY.lock() {
        return p;
    }
    if pads_held_back() {
        sync_seat_from_shm(true);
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
            InputMode::BlockAll => Policy::BlockAll,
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
    static FIRST: OnceLock<std::time::Instant> = OnceLock::new();
    let waited = FIRST.get_or_init(std::time::Instant::now).elapsed();
    if waited >= BLOCK_WAIT {
        static TOLD: AtomicBool = AtomicBool::new(false);
        if !TOLD.swap(true, Ordering::Relaxed) {
            log!(
                "input: this split-screen copy's input block still hasn't arrived after {} s: keeping controllers isolated so copies don't cross-talk",
                BLOCK_WAIT.as_secs()
            );
        }
    } else {
        static TOLD: AtomicBool = AtomicBool::new(false);
        if !TOLD.swap(true, Ordering::Relaxed) {
            log!(
                "input: the game asks for controllers before this copy's input block came: it has none until then (not the PC's every controller)"
            );
        }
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

/// Each hooked function gets a slot of its own (its own detour function, so a call
/// always goes on to the function it came from), kept for the life of the process.
pub(super) struct Slots<T: retour::Function, const N: usize> {
    addrs: Mutex<[usize; N]>,
    hooks: [OnceLock<GenericDetour<T>>; N],
}

impl<T: retour::Function, const N: usize> Slots<T, N> {
    pub(super) const fn new() -> Self {
        Slots {
            addrs: Mutex::new([0; N]),
            hooks: [const { OnceLock::new() }; N],
        }
    }
}

static STATES: Slots<GetState, 12> = Slots::new();
/// Whether each `STATES` hook slot is `XInputGetStateEx` (ordinal 100, keeps Guide bit `0x0400`).
static STATES_IS_EX: [AtomicBool; 12] = [const { AtomicBool::new(false) }; 12];
static KEYSTROKES: Slots<GetKeystroke, 6> = Slots::new();
static SET_STATES: Slots<SetState, 6> = Slots::new();
static CAPABILITIES: Slots<GetCapabilities, 6> = Slots::new();
static CAPABILITIES_EX: Slots<GetCapabilitiesEx, 6> = Slots::new();
static ENABLES: Slots<XInputEnableFn, 6> = Slots::new();
static BATTERIES: Slots<GetBattery, 6> = Slots::new();
static AUDIO_IDS: Slots<GetAudioDeviceIds, 6> = Slots::new();
static DSOUND_GUIDS: Slots<GetDSoundGuids, 6> = Slots::new();
static RAW_INFO_W: OnceLock<GenericDetour<GetRawInputDeviceInfo>> = OnceLock::new();
static RAW_INFO_A: OnceLock<GenericDetour<GetRawInputDeviceInfo>> = OnceLock::new();
static RAW: OnceLock<GenericDetour<GetRawInputData>> = OnceLock::new();
static RAW_BUFFER: OnceLock<GenericDetour<GetRawInputBuffer>> = OnceLock::new();
static RAW_LIST: OnceLock<GenericDetour<GetRawInputDeviceList>> = OnceLock::new();
static ASYNC_KEY: OnceLock<GenericDetour<GetAsyncKeyStateFn>> = OnceLock::new();
static KEY_STATE: OnceLock<GenericDetour<GetKeyStateFn>> = OnceLock::new();
static KEYBOARD_STATE: OnceLock<GenericDetour<GetKeyboardStateFn>> = OnceLock::new();
static CURSOR_POS: OnceLock<GenericDetour<GetCursorPosFn>> = OnceLock::new();

/// Virtual-key codes PeerParty claims with Shift for its overlay (`HostMsg::Hotkeys`).
static OVERLAY_HOTKEYS: [AtomicBool; 256] = [const { AtomicBool::new(false) }; 256];
static ANY_OVERLAY_HOTKEY: AtomicBool = AtomicBool::new(false);
static SUPPRESSED_RAW_HOTKEY: [AtomicBool; 256] = [const { AtomicBool::new(false) }; 256];
static SUPPRESSED_MSG_HOTKEY: [AtomicBool; 256] = [const { AtomicBool::new(false) }; 256];

/// Updates the set of `Shift+<vk>` overlay hotkeys PeerParty is claiming for this game.
pub fn set_overlay_hotkeys(vks: &[u32]) {
    let mut any = false;
    for i in 0..256 {
        let on = vks.contains(&(i as u32));
        OVERLAY_HOTKEYS[i].store(on, Ordering::Relaxed);
        if !on {
            SUPPRESSED_RAW_HOTKEY[i].store(false, Ordering::Relaxed);
            SUPPRESSED_MSG_HOTKEY[i].store(false, Ordering::Relaxed);
        }
        any |= on;
    }
    ANY_OVERLAY_HOTKEY.store(any, Ordering::Release);
}

#[inline]
pub(super) fn has_overlay_hotkeys() -> bool {
    ANY_OVERLAY_HOTKEY.load(Ordering::Acquire)
}

#[inline]
pub(super) fn is_overlay_hotkey(vk: u32) -> bool {
    has_overlay_hotkeys()
        && usize::try_from(vk)
            .ok()
            .and_then(|i| OVERLAY_HOTKEYS.get(i))
            .is_some_and(|b| b.load(Ordering::Relaxed))
}

#[inline]
pub(super) fn real_shift_down() -> bool {
    ASYNC_KEY
        .get()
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
    if !is_overlay_hotkey(u32::from(vk)) {
        return false;
    }
    let idx = vk as usize;
    if !is_break && shift_down() {
        SUPPRESSED_RAW_HOTKEY[idx].store(true, Ordering::Relaxed);
        return true;
    }
    if is_break {
        return SUPPRESSED_RAW_HOTKEY[idx].swap(false, Ordering::Relaxed);
    }
    false
}

/// Returns true if a dispatched `WM_KEYDOWN`/`WM_KEYUP` message should be suppressed
/// before `DispatchMessage` hands it to `WndProc` (including in-process overlay hooks).
pub fn should_suppress_key_msg(msg: u32, wparam: usize) -> bool {
    if !has_overlay_hotkeys() {
        return false;
    }
    const WM_KEYDOWN: u32 = 0x0100;
    const WM_KEYUP: u32 = 0x0101;
    const WM_SYSKEYDOWN: u32 = 0x0104;
    const WM_SYSKEYUP: u32 = 0x0105;
    let vk = (wparam & 0xFF) as u32;
    if !is_overlay_hotkey(vk) {
        return false;
    }
    match msg {
        WM_KEYDOWN | WM_SYSKEYDOWN if real_shift_down() => {
            SUPPRESSED_MSG_HOTKEY[vk as usize].store(true, Ordering::Relaxed);
            true
        }
        WM_KEYUP | WM_SYSKEYUP => SUPPRESSED_MSG_HOTKEY[vk as usize].swap(false, Ordering::Relaxed),
        _ => false,
    }
}

static INSTALL: Once = Once::new();
/// Reads held back while the overlay showed: XInput states, raw-input reports.
static HELD_XINPUT: AtomicU32 = AtomicU32::new(0);
static HELD_RAW: AtomicU32 = AtomicU32::new(0);
/// Raw-input keyboard and mouse reports held while the overlay showed in a copy not in
/// split screen (`keep_raw`): taken out whole or passed on as their releases alone.
/// Counted apart from each other and from `HELD_RAW`, which has the other reports held
/// back (controllers').
static HELD_RAW_KEYS: AtomicU32 = AtomicU32::new(0);
static HELD_RAW_MOUSE: AtomicU32 = AtomicU32::new(0);
/// Keyboard and mouse input that still reached the game while the overlay showed (a copy
/// not in split screen lets the Win32 paths through under `BlockAll`), logged and reset by
/// `hidden`: raw-input keyboard and mouse reports, key-state answers of a key that went
/// up and down again, cursor positions that moved. GameInput's are in `gameinput`.
static REACHED_RAW_KEYS: AtomicU32 = AtomicU32::new(0);
static REACHED_RAW_MOUSE: AtomicU32 = AtomicU32::new(0);
static REACHED_KEYS: AtomicU32 = AtomicU32::new(0);
static REACHED_CURSOR: AtomicU32 = AtomicU32::new(0);
/// Per key-state path (`GetAsyncKeyState`, `GetKeyState`, `GetKeyboardState`), the keys
/// answered up during this opening: a key held from before it opened (the hotkey's Shift)
/// isn't input until it has been up.
static KEY_SEEN_UP: [[AtomicBool; 256]; 3] = [const { [const { AtomicBool::new(false) }; 256] }; 3];
/// The last cursor position answered during this opening, packed like `LAST_CURSOR`.
static REACHED_CURSOR_AT: AtomicU64 = AtomicU64::new(u64::MAX);
/// Per-30 s split-screen diagnostics (`log_summary`).
static XINPUT_CALLS: AtomicU32 = AtomicU32::new(0);
static XINPUT_OK: AtomicU32 = AtomicU32::new(0);
static XINPUT_ERR: AtomicU32 = AtomicU32::new(0);
static XINPUT_ACTIVE: AtomicU32 = AtomicU32::new(0);
static XINPUT_ABSENT: AtomicU32 = AtomicU32::new(0);
static XINPUT_STANDBY: AtomicU32 = AtomicU32::new(0);
/// Last `dwPacketNumber` returned to the game per XInput port `0..3`, kept frozen when
/// transitioning from a tentative real pad into `Route::Standby` so HUD glyphs don't flip.
static LAST_XINPUT_PKT: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
/// True once Standby served at least one probe, for logging the Standby -> Connected transition.
static WAS_STANDBY: AtomicBool = AtomicBool::new(false);
/// Cloaked Raw Input `&IG_` anchor handle exposed while in Standby (0 when none).
static STANDBY_RAW_HANDLE: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
static RAW_LIST_PROBES: AtomicU32 = AtomicU32::new(0);
pub(super) static WINMM_PROBES: AtomicU32 = AtomicU32::new(0);
/// The absent answers by the controller number the game asked for (0 to 3, higher in 3).
static XINPUT_ABSENT_BY_PAD: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
/// When the game last asked XInput for its controller 0 (`since_start_ms`; 0 never).
static XINPUT_PAD0_AT_MS: AtomicU64 = AtomicU64::new(0);
static XINPUT_REENTRANT: AtomicU32 = AtomicU32::new(0);
/// Latched per XInput port `0..3` when in-process `XInputGetState(Ex)` reads at rest while
/// SHM has live input, e.g. suppressed by an overlay or background-focus hook in the game.
static XINPUT_USE_SHM: [AtomicBool; 4] = [const { AtomicBool::new(false) }; 4];
/// Physical XInput slots (`0..4`) that have latched to SHM fallback.
static XINPUT_PHYS_USE_SHM: [AtomicBool; 4] = [const { AtomicBool::new(false) }; 4];

static XINPUT_DEAD_SINCE_MS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static XINPUT_REAL_PKT: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
/// Offset added to SHM's `packet_number` once `XINPUT_USE_SHM[port]` latches so the first
/// fallback read never collides with the frozen `dwPacketNumber` from in-process XInput.
static XINPUT_SHM_PKT_OFFSET: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
const XINPUT_GUIDE_BIT: u16 = 0x0400;
const XINPUT_SHM_FALLBACK_MS: u64 = 50;
static RAW_HID_KEPT: AtomicU32 = AtomicU32::new(0);
static RAW_HID_DROPPED: AtomicU32 = AtomicU32::new(0);
static INSTALLED: AtomicBool = AtomicBool::new(false);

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
    if shm::init_from_env() {
        install();
    }
}

/// Attaches a virtual input SHM block announced by the host via `HostMsg::InputShm`.
/// The split-screen session's window, from the input block (0: none).
pub fn compositor_hwnd() -> u64 {
    shm::compositor_hwnd()
}

pub fn attach_shm(name: &str) {
    if skipped() {
        return;
    }
    if shm::attach(name) {
        install();
    }
}

/// Hooks input APIs loaded in the process (called when the overlay opens or an input SHM
/// block is attached, which for a split-screen copy is the hook's own start, under the
/// loader lock).
pub fn install() {
    if skipped() {
        return;
    }
    INSTALL.call_once(|| {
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
        INSTALLED.store(true, Ordering::Relaxed);
        log!("input: {n} input entry points hooked{}", if crate::watch::in_loader() { " (at start: GameInput's object methods and Windows.Gaming.Input's on a thread once the loader lock is free)" } else { "" });
        if shm::attached() {
            // A split-screen copy's CreateFile keeps other players' controllers from it
            // (device.rs `refuse_open`): the file hooks go in even when it has no saves
            // of its own. Off this thread: it may hold the loader lock.
            let _ = std::thread::Builder::new().name("peerparty-input".into()).spawn(crate::saves::arm_now);
        }
        // Hook RoGetActivationFactory early so WGI gamepads are intercepted synchronously
        // the moment the game creates them (no polling race).
        wgi::hook_factory();
    });
    // Windows.Gaming.Input's methods are found through a connected pad, so this is
    // tried at every opening until it works; GameInput's through objects of its own,
    // which mustn't be made under the loader lock (its start-up waits on threads).
    if crate::watch::in_loader() {
        let _ = std::thread::Builder::new()
            .name("peerparty-input".into())
            .spawn(install_objects);
    } else {
        install_objects();
    }
}

/// The hooks found through an input DLL's own objects.
fn install_objects() {
    let n = wgi::install() + gameinput::install();
    if n > 0 {
        log!("input: {n} more input entry points hooked");
    }
}

/// What changed in this copy's controller seat for `window::notify_devices_changed`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceChange {
    /// A controller arrived (or replaced an earlier one).
    pub arrived: bool,
    /// An earlier controller went away (unplugged or swapped out).
    pub removed: bool,
    /// Cached HID interface path (NUL-terminated UTF-16) of the arriving controller
    /// when known; falls back to a synthetic HID path when `None`.
    pub arrival_path: Option<Vec<u16>>,
    /// Cached HID interface path (NUL-terminated UTF-16) of the departing controller
    /// when known; falls back to a synthetic HID path when `None`.
    pub removal_path: Option<Vec<u16>>,
    /// Real Raw Input `hDevice` handle for `WM_INPUT_DEVICE_CHANGE` (`GIDC_ARRIVAL`).
    pub arrival_raw_handle: Option<isize>,
    /// Real Raw Input `hDevice` handle for `WM_INPUT_DEVICE_CHANGE` (`GIDC_REMOVAL`).
    pub removal_raw_handle: Option<isize>,
}

/// Per-port seat state `(connected, slot_plus_one, hid_key)` as of the last `devices_changed`
/// notification, separate from `SEAT_*` which `policy()` may update before the IPC arrives.
static LAST_NOTIFIED_SEAT: Mutex<
    [(bool, u32, u64); peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE],
> = Mutex::new([(false, 0, 0); peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE]);

/// Classifies a seat transition `(connected, slot_plus_one, hid_key)` into
/// `(arrived, removed)` for `WM_DEVICECHANGE`.
fn classify_seat_change(prev: (bool, u32, u64), now: (bool, u32, u64)) -> (bool, bool) {
    let (was, old_slot, old_key) = prev;
    let (is, new_slot, new_key) = now;
    match (was, is) {
        (false, true) => (true, false),
        (true, false) | (false, false) => (false, true),
        (true, true) => {
            // A pure HID-key enrichment (0 -> non-zero on the same XInput slot) is the
            // same physical pad; any other slot or key switch is a removal + arrival.
            let swapped =
                old_slot != new_slot || (old_key != 0 && new_key != 0 && old_key != new_key);
            (true, swapped)
        }
    }
}

/// Controllers came or went (`HostMsg::DevicesChanged`, the session's seat changes too):
/// refreshes the seat from SHM, forgets stale device caches, and hooks Windows.Gaming.Input
/// if it had no controller to hook through before.
pub fn devices_changed() -> DeviceChange {
    reset_xinput_shm_fallback();
    sync_seat_from_shm(pads_held_back());
    let change = if shm::attached() {
        let mut now = [(false, 0u32, 0u64); peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE];
        if let Some((pads, count)) = *SEAT_PADS.lock() {
            let n = (count as usize).min(now.len());
            for i in 0..n {
                let p = pads[i];
                now[i] = (
                    p.connected,
                    p.xinput_slot.map_or(0, |k| u32::from(k) + 1),
                    p.hid_key,
                );
            }
        } else {
            now[0] = (
                seat_status() == SeatStatus::Controller,
                SEAT_SLOT.load(Ordering::Relaxed),
                SEAT_KEY.load(Ordering::Relaxed),
            );
        }
        let prev = {
            let mut last = LAST_NOTIFIED_SEAT.lock();
            std::mem::replace(&mut *last, now)
        };
        let mut arrived = false;
        let mut removed = false;
        let mut arrival_path = None;
        let mut removal_path = None;
        let mut arrival_raw_handle = None;
        let mut removal_raw_handle = None;
        let staying_in_standby = !now.iter().any(|p| p.0)
            && matches!(topology(), Policy::Virtual(s) if s.is_pad_standby());
        let keeping_carrier =
            matches!(topology(), Policy::Virtual(s) if device::needs_carrier_anchor(&s));
        let old_standby_raw = if !keeping_carrier {
            device::set_standby_anchor(None);
            STANDBY_RAW_HANDLE.swap(0, Ordering::Relaxed)
        } else {
            0
        };
        if now.iter().any(|p| p.0) {
            if WAS_STANDBY.swap(false, Ordering::Relaxed) {
                let absent = XINPUT_ABSENT_BY_PAD
                    .each_ref()
                    .map(|a| a.load(Ordering::Relaxed));
                log!(
                    "input: seat transitioned from cloaked standby to connected controller (xinput_slot={:?}, hid_key={:#x}, standby_xinput_calls={}, total_xinput_calls={}, absent_by_pad={:?})",
                    now[0].1.checked_sub(1),
                    now[0].2,
                    XINPUT_STANDBY.load(Ordering::Relaxed),
                    XINPUT_CALLS.load(Ordering::Relaxed),
                    absent,
                );
            }
        } else if !staying_in_standby {
            WAS_STANDBY.store(false, Ordering::Relaxed);
        }
        for i in 0..now.len() {
            if prev[i] == now[i]
                && !(i == 0 && !now[i].0 && prev.iter().all(|p| !p.0) && now.iter().all(|p| !p.0))
            {
                continue;
            }
            let (a, r) = classify_seat_change(prev[i], now[i]);
            if a {
                arrived = true;
                if arrival_path.is_none() {
                    arrival_path = device::cached_path_for(now[i].2);
                }
                if arrival_raw_handle.is_none() {
                    arrival_raw_handle = device::raw_handle_for_hid(now[i].2);
                }
            }
            if r && !staying_in_standby {
                removed = true;
                if removal_path.is_none() {
                    removal_path = device::cached_path_for(prev[i].2);
                }
                if removal_raw_handle.is_none() {
                    removal_raw_handle = device::raw_handle_for_hid(prev[i].2);
                }
            }
        }
        if old_standby_raw != 0 && Some(old_standby_raw) != arrival_raw_handle {
            removed = true;
            if removal_raw_handle.is_none() {
                removal_raw_handle = Some(old_standby_raw);
            }
        }
        DeviceChange {
            arrived,
            removed,
            arrival_path,
            removal_path,
            arrival_raw_handle,
            removal_raw_handle,
        }
    } else {
        DeviceChange {
            arrived: true,
            ..Default::default()
        }
    };
    if skipped() || !INSTALLED.load(Ordering::Relaxed) {
        return change;
    }
    device::forget_devices();
    hid::devices_changed();
    dinput::devices_changed();
    audio::devices_changed();
    wgi::devices_changed();
    gameinput::devices_changed();
    if !crate::watch::in_loader() {
        install_objects();
    }
    change
}

/// Into the log every 30 s in split screen: how the game read controllers and what the
/// copy's virtual input block currently holds.
pub fn log_summary() {
    if !shm::attached() {
        return;
    }
    // Windows.Gaming.Input not hooked yet (no controller in its lists before): again.
    if INSTALLED.load(Ordering::Relaxed) {
        wgi::install();
    }
    let take = |a: &AtomicU32| a.swap(0, Ordering::Relaxed);
    let (calls, ok, err, active, absent, standby, reent) = (
        take(&XINPUT_CALLS),
        take(&XINPUT_OK),
        take(&XINPUT_ERR),
        take(&XINPUT_ACTIVE),
        take(&XINPUT_ABSENT),
        take(&XINPUT_STANDBY),
        take(&XINPUT_REENTRANT),
    );
    let absent_by_pad = XINPUT_ABSENT_BY_PAD.each_ref().map(take);
    let (raw_kept, raw_drop, raw_list, winmm, di) = (
        take(&RAW_HID_KEPT),
        take(&RAW_HID_DROPPED),
        take(&RAW_LIST_PROBES),
        take(&WINMM_PROBES),
        take(&dinput::READS),
    );
    let (hid_own, hid_unplugged) = hid::take_counts();
    let hid_blocked = hid::take_blocked_writes();
    let wgi_reads = wgi::take_reads();
    let own_hid = OWN_HID_READ[0].load(Ordering::Relaxed);
    let policy = policy();
    let unasked = match &policy {
        Policy::Virtual(s) => pad0_unasked(
            s.pad.connected,
            SEAT_AT_MS.load(Ordering::Relaxed),
            XINPUT_PAD0_AT_MS.load(Ordering::Relaxed),
            since_start_ms(),
        ),
        _ => None,
    };
    let unasked = unasked.map_or(String::new(), |(age, before)| {
        format!("; the game hasn't asked XInput for its controller 0 since this copy's controller came {age} s ago (it last asked {before} s before that, and looks again only on a change it notices itself)")
    });
    let state = match policy {
        Policy::Virtual(s) => format!(
            "Virtual(connected={}, standby={}, xinput_slot={:?}, hid_key={:#x}, pkt={}, btns={:#06x})",
            s.pad.connected,
            s.is_pad_standby(),
            s.pad.xinput_slot,
            s.pad.hid_key,
            s.pad.packet_number,
            s.pad.xinput_buttons(),
        ),
        Policy::BlockAll => "BlockAll".into(),
        Policy::PassThrough => "PassThrough".into(),
    };
    let real_pkt = XINPUT_REAL_PKT[0].load(Ordering::Relaxed);
    let shm_fb = if XINPUT_USE_SHM.iter().any(|b| b.load(Ordering::Relaxed)) {
        ", shm_fallback=true"
    } else {
        ""
    };
    let standby_note = if standby > 0 {
        format!(", {standby} standby")
    } else {
        String::new()
    };
    log!(
        "input: last 30 s: XInput {calls} calls ({ok} ok, {err} err, {active} active, {absent} absent [controllers 0-3: {}/{}/{}/{}]{standby_note}, {reent} nested, real_pkt={real_pkt}{shm_fb}), HID {hid_own} own/{hid_unplugged} unplugged/{hid_blocked} writes held back, RawInput HID {raw_kept} kept/{raw_drop} dropped (list={raw_list}), WinMM {winmm}, DirectInput {di}, WGI {wgi_reads} ({}); state={state}, own_hid={own_hid:#x}{unasked}",
        absent_by_pad[0],
        absent_by_pad[1],
        absent_by_pad[2],
        absent_by_pad[3],
        wgi::status()
    );
}

/// A split-screen copy whose seat got its controller while the game ran, when the game
/// asked XInput for its controller 0 before that but not since: it looked for controllers
/// at the wrong moment (the seat came just after) and hasn't looked again. The seat's
/// age and how long before it the game last asked, in seconds; None otherwise (no
/// controller, asked since, never asked: it reads controllers some other way, or the
/// seat is under 5 s old).
fn pad0_unasked(
    connected: bool,
    seat_at_ms: u64,
    pad0_at_ms: u64,
    now_ms: u64,
) -> Option<(u64, u64)> {
    if !connected || seat_at_ms == 0 || pad0_at_ms == 0 || pad0_at_ms >= seat_at_ms {
        return None;
    }
    let age = now_ms.saturating_sub(seat_at_ms);
    (age >= 5000).then(|| (age / 1000, (seat_at_ms - pad0_at_ms).div_ceil(1000)))
}

/// The overlay closed: what was held for this opening goes.
pub fn hidden() {
    if INSTALLED.load(Ordering::Relaxed) {
        dinput::hidden();
        wgi::hidden();
        gameinput::hidden();
        hid::hidden();
    }
    log!("{}", take_held());
    log!("{}", take_reached());
}

fn take(counter: &AtomicU32) -> u32 {
    counter.swap(0, Ordering::Relaxed)
}

/// The "held back" log line for the opening that ended, and a fresh start for the next.
fn take_held() -> String {
    let (x, r, rk, rm, d, h) = (
        take(&HELD_XINPUT),
        take(&HELD_RAW),
        take(&HELD_RAW_KEYS),
        take(&HELD_RAW_MOUSE),
        take(&dinput::HELD),
        hid::take_held(),
    );
    format!(
        "input: held back while the overlay showed: {x} XInput reads, {r} raw-input reports, {rk} raw-input keyboard reports, {rm} raw-input mouse reports, {d} DirectInput reads, {h} HID reads"
    )
}

/// The "reached the game" log line for the opening that ended, and a fresh start for the
/// next (the counts, and the keys' and the cursor's state of it).
fn take_reached() -> String {
    let [gk, gm, gp] = gameinput::take_reached();
    let (rk, rm, ks, cur) = (
        take(&REACHED_RAW_KEYS),
        take(&REACHED_RAW_MOUSE),
        take(&REACHED_KEYS),
        take(&REACHED_CURSOR),
    );
    for path in &KEY_SEEN_UP {
        path.iter().for_each(|k| k.store(false, Ordering::Relaxed));
    }
    REACHED_CURSOR_AT.store(u64::MAX, Ordering::Relaxed);
    format!(
        "input: reached the game while the overlay showed: GameInput {gk} keyboard/{gm} mouse/{gp} controller readings, {rk} raw-input keyboard reports, {rm} raw-input mouse reports, {ks} key-state presses, {cur} cursor moves"
    )
}

/// A controller module loaded (`watch.rs`): GameInput and XInput at once in a game with
/// the overlay or input SHM on, DirectInput after hooks first installed.
/// Windows' sound device API loaded (mmdevapi.dll, watch.rs): in a copy in a pane, the
/// other players' controllers' sound devices are left out of what the game finds
/// (audio.rs). Hooked at once: games pick their sound devices at start.
pub fn audio_loaded() {
    if crate::window::in_pane() && !skipped() {
        audio::install();
    }
}

pub fn module_loaded(name: &str) {
    let lower = name.to_ascii_lowercase();
    if matches!(lower.as_str(), "hid.dll" | "hid") {
        hid::module_loaded();
        return;
    }
    let early = (crate::ipc::enabled() || shm::attached()) && !skipped();
    if lower == "combase.dll" {
        if early || INSTALLED.load(Ordering::Relaxed) {
            wgi::hook_factory();
        }
        return;
    }
    if lower == "windows.gaming.input.dll" {
        // Loaded after the other hooks went in (a split-screen copy's go in when its
        // input block comes, often before the game starts on its controllers): without
        // this its reads stay unhooked, and every copy gets every controller.
        if early || INSTALLED.load(Ordering::Relaxed) {
            wgi::hook_factory();
            wgi::install();
        }
        return;
    }
    if lower.starts_with("gameinput") {
        if early {
            gameinput::module_loaded(&lower);
        }
        return;
    }
    if !INSTALLED.load(Ordering::Relaxed)
        && !(early
            && (XINPUT.contains(&lower.as_str())
                || matches!(lower.as_str(), "dinput8.dll" | "dinput.dll" | "winmm.dll")))
    {
        return;
    }
    let n = if XINPUT.contains(&lower.as_str()) {
        hook_xinput(&lower)
    } else if lower == "dinput8.dll" || lower == "dinput.dll" {
        // By its export alone: calling into it (DirectInput8Create) can't be done from
        // a load notification, where the loader lock is held and dinput8's own start-up
        // hasn't run.
        dinput::module_loaded()
    } else if lower == "winmm.dll" {
        joy::module_loaded()
    } else {
        return;
    };
    log!("input: {name} loaded, {n} hooked");
}

pub(super) fn module(name: &str) -> Option<windows_sys::Win32::Foundation::HMODULE> {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let m = unsafe { GetModuleHandleW(wide.as_ptr()) };
    (!m.is_null()).then_some(m)
}

pub(super) fn proc_addr(
    m: windows_sys::Win32::Foundation::HMODULE,
    name: *const u8,
) -> Option<usize> {
    use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
    unsafe { GetProcAddress(m, name) }.map(|f| f as usize)
}

/// Detours `addr` once (by address: several names can share one function), with the
/// first free slot's detour function.
fn arm_slot<T, const N: usize>(
    slots: &Slots<T, N>,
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
        let target: T = unsafe { T::from_ptr(addr as *const ()) };
        match unsafe { GenericDetour::new(target, detours[i]) } {
            Ok(h) => {
                let _ = slots.hooks[i].set(h);
                before_enable(i);
                if let Err(e) = crate::sys::hook::frozen(addr, || unsafe {
                    slots.hooks[i].get().unwrap().enable()
                }) {
                    log!("input {label}: {e}");
                    // The slot keeps this detour (a OnceLock), so it can't be handed out again.
                    addrs[i] = usize::MAX;
                    return None;
                }
                addrs[i] = addr;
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
    slots: &Slots<T, N>,
    addr: usize,
    detours: [T; N],
    label: &str,
) -> usize
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    usize::from(arm_slot(slots, addr, detours, label, |_| {}).is_some())
}

pub(super) fn arm_once<T>(
    cell: &OnceLock<GenericDetour<T>>,
    addr: usize,
    detour: T,
    label: &str,
) -> usize
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    if addr == 0 {
        return 0;
    }
    let target: T = unsafe { T::from_ptr(addr as *const ()) };
    usize::from(
        crate::sys::detour::try_arm(cell, target, detour, "input", label, true)
            == crate::sys::detour::Armed::Hooked,
    )
}

/// The function at `i` of `obj`'s COM vtable.
pub(super) fn slot(obj: usize, i: usize) -> usize {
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
