//! Per-instance virtual viewport / resolution spoofing and focus spoofing for
//! multi-instance split-screen sessions, driven by `protocol::session::InstanceSpec`
//! (`PEERPARTY_INSTANCE` at start-up and live `HostMsg::Instance` updates).
//!
//! Opt-in: when no `InstanceSpec` asks for a virtual viewport or focus spoofing (normal
//! single-instance play), hooks either stay uninstalled or pass straight through after
//! a single atomic flag check.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Once, OnceLock};
use peerparty_core::sync::Mutex;
use std::time::{Duration, Instant};

use peerparty_protocol::session::{InstanceSpec, PaneRect};
use retour::GenericDetour;
use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GWL_EXSTYLE, GWL_STYLE, GWLP_WNDPROC, GetClientRect, GetWindow, GetWindowLongW,
    GetWindowThreadProcessId, IsWindowVisible, SW_HIDE, SW_SHOWNOACTIVATE, SWP_FRAMECHANGED,
    SWP_NOACTIVATE, SWP_NOZORDER, SetWindowLongW, SetWindowPos, WS_BORDER, WS_CAPTION,
    WS_CHILD, WS_DLGFRAME, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_MAXIMIZEBOX,
    WS_MINIMIZEBOX, WS_OVERLAPPEDWINDOW, WS_POPUP, WS_SYSMENU, WS_THICKFRAME, WS_VISIBLE,
};

use crate::log;
use crate::sys::pe::Export;
use crate::sys::win::{proc_addr, wide};


mod device;
mod display;
mod focus;
mod messages;
mod placement;
mod zorder;
#[cfg(test)]
mod tests;

pub use device::notify_devices_changed;
#[cfg(test)]
pub use display::{spoof_system_metric};
pub(crate) use display::{monitor_device_name, pane_monitor, screen_for_caller, modes_for_caller};
#[cfg(test)]
pub use focus::{clean_forwarded_key_lparam, should_suppress_focus_loss, spoof_focus_hwnd, spoof_foreground_call, spoof_raw_input_wparam, upgrade_raw_input_device};
#[cfg(test)]
pub(crate) use focus::{is_wrapped_for_test, wrap_window_for_test};
#[cfg_attr(not(test), allow(unused_imports))]
pub use messages::{forwarded_key, log_mouse, post_forwarded_input, track_mouse_flags};
#[cfg_attr(not(test), allow(unused_imports))]
pub use placement::{contained_ex_style, kept_show, kept_style, kept_style_for, kept_window_pos, kept_window_pos_zorder, helper_window_pos_zorder, restore_from_compositor, should_contain_created_window, should_defer_create_visible, should_sink_helper_window};
#[cfg_attr(not(test), allow(unused_imports))]
pub(crate) use placement::{sync_window_size, target_window_size};
#[cfg(test)]
pub use zorder::{dialog_pane_place, pane_place, show_leaves_front};

#[allow(unused_imports)]
use device::*;
#[allow(unused_imports)]
use display::*;
#[allow(unused_imports)]
use focus::*;
#[allow(unused_imports)]
use messages::*;
#[allow(unused_imports)]
use placement::*;
#[allow(unused_imports)]
use zorder::*;

fn module(name: &str) -> Option<windows_sys::Win32::Foundation::HMODULE> {
    let m = unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(wide(name).as_ptr()) };
    (!m.is_null()).then_some(m)
}

type GetSystemMetricsFn = unsafe extern "system" fn(i32) -> i32;
/// `ChangeDisplaySettingsExW/A(device, mode, hwnd, flags, param)`.
type ChangeDisplayExFn = unsafe extern "system" fn(usize, usize, isize, u32, usize) -> i32;
/// `ChangeDisplaySettingsW/A(mode, flags)`.
type ChangeDisplayFn = unsafe extern "system" fn(usize, u32) -> i32;
type GetMonitorInfoWFn = unsafe extern "system" fn(isize, *mut MonitorInfo) -> i32;
type GetMonitorInfoAFn = unsafe extern "system" fn(isize, *mut MonitorInfo) -> i32;
type EnumDisplaySettingsWFn = unsafe extern "system" fn(*const u16, u32, *mut u8) -> i32;
type EnumDisplaySettingsAFn = unsafe extern "system" fn(*const u8, u32, *mut u8) -> i32;
type GetForegroundWindowFn = unsafe extern "system" fn() -> isize;
type SetForegroundWindowFn = unsafe extern "system" fn(isize) -> i32;
type BringWindowToTopFn = unsafe extern "system" fn(isize) -> i32;
type GetActiveWindowFn = unsafe extern "system" fn() -> isize;
type GetFocusFn = unsafe extern "system" fn() -> isize;
type CreateDialogParamWFn = unsafe extern "system" fn(isize, *const u16, isize, isize, isize) -> isize;
type CreateDialogParamAFn = unsafe extern "system" fn(isize, *const u8, isize, isize, isize) -> isize;
type CreateDialogIndirectParamWFn = unsafe extern "system" fn(isize, *const u8, isize, isize, isize) -> isize;
type CreateDialogIndirectParamAFn = unsafe extern "system" fn(isize, *const u8, isize, isize, isize) -> isize;
type RegisterRawInputDevicesFn = unsafe extern "system" fn(*const RawInputDevice, u32, u32) -> i32;
type TranslateMessageFn = unsafe extern "system" fn(*const Msg) -> i32;
type TrackMouseEventFn = unsafe extern "system" fn(*mut TrackMouse) -> i32;
type DispatchMessageWFn = unsafe extern "system" fn(*const Msg) -> isize;
type PeekMessageFn = unsafe extern "system" fn(*mut Msg, isize, u32, u32, u32) -> i32;
type GetMessageFn = unsafe extern "system" fn(*mut Msg, isize, u32, u32) -> i32;
type WindowFromPointFn = unsafe extern "system" fn(POINT) -> isize;
type ChildWindowFromPointFn = unsafe extern "system" fn(isize, POINT) -> isize;
type ChildWindowFromPointExFn = unsafe extern "system" fn(isize, POINT, u32) -> isize;
type SetCaptureFn = unsafe extern "system" fn(isize) -> isize;
type GetCaptureFn = unsafe extern "system" fn() -> isize;
type ReleaseCaptureFn = unsafe extern "system" fn() -> i32;
type CreateWindowExAFn = unsafe extern "system" fn(u32, *const u8, *const u8, u32, i32, i32, i32, i32, isize, isize, isize, *const core::ffi::c_void) -> isize;
type SetWindowPosFn = unsafe extern "system" fn(isize, isize, i32, i32, i32, i32, u32) -> i32;
type MoveWindowFn = unsafe extern "system" fn(isize, i32, i32, i32, i32, i32) -> i32;
type SetWindowLongFn = unsafe extern "system" fn(isize, i32, i32) -> i32;
type SetWindowLongPtrFn = unsafe extern "system" fn(isize, i32, isize) -> isize;
/// `GetWindowLongPtrW/A`, or on x86 `GetWindowLongW/A` (the same call there).
type GetWindowLongPtrFn = unsafe extern "system" fn(isize, i32) -> isize;
type ShowWindowFn = unsafe extern "system" fn(isize, i32) -> i32;
type DestroyWindowFn = unsafe extern "system" fn(isize) -> i32;
type EnumDisplaySettingsExWFn = unsafe extern "system" fn(*const u16, u32, *mut u8, u32) -> i32;
type EnumDisplaySettingsExAFn = unsafe extern "system" fn(*const u8, u32, *mut u8, u32) -> i32;
type GetSystemMetricsForDpiFn = unsafe extern "system" fn(i32, u32) -> i32;
type EnumDisplayMonitorsFn = unsafe extern "system" fn(isize, *const RECT, Option<unsafe extern "system" fn(isize, isize, *mut RECT, isize) -> i32>, isize) -> i32;
type CreateWindowExWFn = unsafe extern "system" fn(
    u32,
    *const u16,
    *const u16,
    u32,
    i32,
    i32,
    i32,
    i32,
    isize,
    isize,
    isize,
    *const core::ffi::c_void,
) -> isize;

/// Win32 `RAWINPUTDEVICE`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawInputDevice {
    pub usage_page: u16,
    pub usage: u16,
    pub flags: u32,
    pub hwnd_target: isize,
}

const HID_USAGE_PAGE_GENERIC: u16 = 0x01;
const HID_USAGE_GENERIC_MOUSE: u16 = 0x02;
const HID_USAGE_GENERIC_JOYSTICK: u16 = 0x04;
const HID_USAGE_GENERIC_GAMEPAD: u16 = 0x05;
const HID_USAGE_GENERIC_KEYBOARD: u16 = 0x06;
const HID_USAGE_GENERIC_MULTI_AXIS: u16 = 0x08;
const RIDEV_REMOVE: u32 = 0x0000_0001;
const RIDEV_INPUTSINK: u32 = 0x0000_0100;
const RIDEV_CAPTUREMOUSE: u32 = 0x0000_0200;
const RIDEV_EXINPUTSINK: u32 = 0x0000_1000;

static GET_METRICS: OnceLock<GenericDetour<GetSystemMetricsFn>> = OnceLock::new();
static CHANGE_DISPLAY_EX_W: OnceLock<GenericDetour<ChangeDisplayExFn>> = OnceLock::new();
static CHANGE_DISPLAY_EX_A: OnceLock<GenericDetour<ChangeDisplayExFn>> = OnceLock::new();
static CHANGE_DISPLAY_W: OnceLock<GenericDetour<ChangeDisplayFn>> = OnceLock::new();
static CHANGE_DISPLAY_A: OnceLock<GenericDetour<ChangeDisplayFn>> = OnceLock::new();
static TOLD_DISPLAY_MODE: AtomicBool = AtomicBool::new(false);
static MONITOR_INFO_W: OnceLock<GenericDetour<GetMonitorInfoWFn>> = OnceLock::new();
static MONITOR_INFO_A: OnceLock<GenericDetour<GetMonitorInfoAFn>> = OnceLock::new();
static ENUM_DISP_W: OnceLock<GenericDetour<EnumDisplaySettingsWFn>> = OnceLock::new();
static ENUM_DISP_A: OnceLock<GenericDetour<EnumDisplaySettingsAFn>> = OnceLock::new();
static GET_FOREGROUND: OnceLock<GenericDetour<GetForegroundWindowFn>> = OnceLock::new();
static SET_FOREGROUND: OnceLock<GenericDetour<SetForegroundWindowFn>> = OnceLock::new();
static BRING_TO_TOP: OnceLock<GenericDetour<BringWindowToTopFn>> = OnceLock::new();
static GET_ACTIVE: OnceLock<GenericDetour<GetActiveWindowFn>> = OnceLock::new();
static GET_FOCUS: OnceLock<GenericDetour<GetFocusFn>> = OnceLock::new();
static CREATE_DIALOG_PARAM_W: OnceLock<GenericDetour<CreateDialogParamWFn>> = OnceLock::new();
static CREATE_DIALOG_PARAM_A: OnceLock<GenericDetour<CreateDialogParamAFn>> = OnceLock::new();
static CREATE_DIALOG_INDIRECT_PARAM_W: OnceLock<GenericDetour<CreateDialogIndirectParamWFn>> = OnceLock::new();
static CREATE_DIALOG_INDIRECT_PARAM_A: OnceLock<GenericDetour<CreateDialogIndirectParamAFn>> = OnceLock::new();
static REGISTER_RAW_INPUT: OnceLock<GenericDetour<RegisterRawInputDevicesFn>> = OnceLock::new();
static CREATE_WINDOW_EX_W: OnceLock<GenericDetour<CreateWindowExWFn>> = OnceLock::new();
static TRANSLATE: OnceLock<GenericDetour<TranslateMessageFn>> = OnceLock::new();
static TRACK_MOUSE: OnceLock<GenericDetour<TrackMouseEventFn>> = OnceLock::new();
static DISPATCH_W: OnceLock<GenericDetour<DispatchMessageWFn>> = OnceLock::new();
static DISPATCH_A: OnceLock<GenericDetour<DispatchMessageWFn>> = OnceLock::new();
static PEEK_MSG_W: OnceLock<GenericDetour<PeekMessageFn>> = OnceLock::new();
static PEEK_MSG_A: OnceLock<GenericDetour<PeekMessageFn>> = OnceLock::new();
static GET_MSG_W: OnceLock<GenericDetour<GetMessageFn>> = OnceLock::new();
static GET_MSG_A: OnceLock<GenericDetour<GetMessageFn>> = OnceLock::new();
static WINDOW_FROM_POINT: OnceLock<GenericDetour<WindowFromPointFn>> = OnceLock::new();
static CHILD_WINDOW_FROM_POINT: OnceLock<GenericDetour<ChildWindowFromPointFn>> = OnceLock::new();
static CHILD_WINDOW_FROM_POINT_EX: OnceLock<GenericDetour<ChildWindowFromPointExFn>> = OnceLock::new();
static REAL_CHILD_WINDOW_FROM_POINT: OnceLock<GenericDetour<ChildWindowFromPointFn>> = OnceLock::new();
static SET_CAPTURE: OnceLock<GenericDetour<SetCaptureFn>> = OnceLock::new();
static GET_CAPTURE: OnceLock<GenericDetour<GetCaptureFn>> = OnceLock::new();
static RELEASE_CAPTURE: OnceLock<GenericDetour<ReleaseCaptureFn>> = OnceLock::new();
thread_local! {
    static VIRTUAL_CAPTURE: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
}
static CREATE_WINDOW_EX_A: OnceLock<GenericDetour<CreateWindowExAFn>> = OnceLock::new();
static SET_WINDOW_POS: OnceLock<GenericDetour<SetWindowPosFn>> = OnceLock::new();
static MOVE_WINDOW: OnceLock<GenericDetour<MoveWindowFn>> = OnceLock::new();
static SET_LONG_W: OnceLock<GenericDetour<SetWindowLongFn>> = OnceLock::new();
static SET_LONG_A: OnceLock<GenericDetour<SetWindowLongFn>> = OnceLock::new();
static SET_LONG_PTR_W: OnceLock<GenericDetour<SetWindowLongPtrFn>> = OnceLock::new();
static SET_LONG_PTR_A: OnceLock<GenericDetour<SetWindowLongPtrFn>> = OnceLock::new();
static GET_LONG_PTR_W: OnceLock<GenericDetour<GetWindowLongPtrFn>> = OnceLock::new();
static GET_LONG_PTR_A: OnceLock<GenericDetour<GetWindowLongPtrFn>> = OnceLock::new();
static SHOW_WINDOW: OnceLock<GenericDetour<ShowWindowFn>> = OnceLock::new();
static DESTROY_WINDOW: OnceLock<GenericDetour<DestroyWindowFn>> = OnceLock::new();
static ENUM_DISP_EX_W: OnceLock<GenericDetour<EnumDisplaySettingsExWFn>> = OnceLock::new();
static ENUM_DISP_EX_A: OnceLock<GenericDetour<EnumDisplaySettingsExAFn>> = OnceLock::new();
static GET_METRICS_DPI: OnceLock<GenericDetour<GetSystemMetricsForDpiFn>> = OnceLock::new();
static ENUM_MONITORS: OnceLock<GenericDetour<EnumDisplayMonitorsFn>> = OnceLock::new();

/// Win32 `TRACKMOUSEEVENT`.
#[repr(C)]
pub struct TrackMouse {
    size: u32,
    flags: u32,
    hwnd: isize,
    hover_time: u32,
}

/// Win32 `MSG` (the fields `TranslateMessage` is judged by come first).
#[repr(C)]
pub struct Msg {
    hwnd: isize,
    message: u32,
    wparam: usize,
    lparam: isize,
}
static RAW_SINKS_UPGRADED: AtomicBool = AtomicBool::new(false);

/// Window chrome bits stripped when a split-screen copy runs inside a compositor pane.
const CHROME_STYLES: u32 =
    WS_CAPTION | WS_THICKFRAME | WS_BORDER | WS_DLGFRAME | WS_MAXIMIZEBOX | WS_MINIMIZEBOX | WS_SYSMENU;

static INSTALL: Once = Once::new();
static VIEWPORT_ACTIVE: AtomicBool = AtomicBool::new(false);
static FOCUS_SPOOF: AtomicBool = AtomicBool::new(false);
static PRIMARY_HWND: AtomicUsize = AtomicUsize::new(0);
/// Whether `PRIMARY_HWND` was confirmed by graphics hooks (`note_game_window`), rather
/// than tentatively chosen when a window was created (`note_created_window`).
static PRIMARY_DRAWN: AtomicBool = AtomicBool::new(false);
/// Top-level windows contained at creation (`contain_created`), so a real game window
/// created after an earlier hidden helper window takes over `PRIMARY_HWND` as soon as it
/// is configured, shown, or brought to the foreground (before its first rendered frame).
static CONTAINED_AT_CREATE: Mutex<Vec<usize>> = Mutex::new(Vec::new());
const MAX_CONTAINED_TRACKED: usize = 32;
static SPEC: Mutex<Option<InstanceSpec>> = Mutex::new(None);

/// `MONITORINFO` prefix (identical for `MONITORINFO` and `MONITORINFOEXW/A`).
#[repr(C)]
struct MonitorInfo {
    cb_size: u32,
    rc_monitor: RECT,
    rc_work: RECT,
    dw_flags: u32,
}

/// `MONITORINFOEXA` (`MONITORINFO` prefix plus `szDevice[32]`).
#[repr(C)]
struct MonitorInfoExA {
    base: MonitorInfo,
    sz_device: [u8; 32],
}

const SM_CXSCREEN: i32 = 0;
const SM_CYSCREEN: i32 = 1;
const SM_CXFULLSCREEN: i32 = 16;
const SM_CYFULLSCREEN: i32 = 17;
const SM_CXVIRTUALSCREEN: i32 = 78;
const SM_CYVIRTUALSCREEN: i32 = 79;

const ENUM_CURRENT_SETTINGS: u32 = u32::MAX;
const ENUM_REGISTRY_SETTINGS: u32 = u32::MAX - 1;

/// Byte offsets of `dmSize`, `dmPelsWidth` and `dmPelsHeight` in `DEVMODEW` and `DEVMODEA`.
const DEVMODEW_SIZE: usize = 68;
const DEVMODEW_PELS_WIDTH: usize = 172;
const DEVMODEW_PELS_HEIGHT: usize = 176;
const DEVMODEA_SIZE: usize = 36;
const DEVMODEA_PELS_WIDTH: usize = 108;
const DEVMODEA_PELS_HEIGHT: usize = 112;

/// Win32 focus-loss messages suppressed while `focus_spoof` is enabled.
pub const WM_ACTIVATE: u32 = 0x0006;
pub const WM_KILLFOCUS: u32 = 0x0008;
pub const WM_ACTIVATEAPP: u32 = 0x001C;
pub const WM_NCACTIVATE: u32 = 0x0086;

/// Loads `PEERPARTY_INSTANCE` (if set) at start-up.
pub fn init_from_env() {
    if let Some(spec) = InstanceSpec::from_env() {
        // Its player is the session's slot for it, claimed when the engine starts.
        peerparty_core::want_slot(spec.slot);
        if let Some(name) = spec.identity_override.as_deref() {
            peerparty_core::want_name(name);
        }
        // A later player's saves are its own from the game's first look at them, not
        // from when its LAN comes up (saves.rs).
        if spec.focus_spoof && crate::config::HookConfig::global().player_slot.is_none() {
            crate::saves::own_slot_from_launcher(spec.slot, "a split-screen session's");
        }
        apply_spec(spec);
    }
    // The player the launcher chose: a session's copy, `--player N`, a numbered
    // `--multi-instance` copy.
    if let Some(slot) = crate::config::HookConfig::global().player_slot {
        peerparty_core::want_slot(slot);
        crate::saves::own_slot_from_launcher(slot, "the launcher's");
    }
}

/// This copy's player in a split-screen session of more than one copy (0 for the
/// first); None alone.
pub fn session_slot() -> Option<u32> {
    if !FOCUS_SPOOF.load(Ordering::Relaxed) {
        return None;
    }
    crate::sys::lock(&SPEC).as_ref().map(|s| s.slot)
}

/// Whether this copy is told it has the focus while another has it (a split-screen
/// session's copy): input it reads should keep coming in the background too.
pub fn focus_spoofed() -> bool {
    FOCUS_SPOOF.load(Ordering::Relaxed)
}

/// Whether this copy's `InstanceSpec` says the session's window draws its frames itself
/// (video/capture.rs).
pub fn compositor_capture() -> bool {
    crate::sys::lock(&SPEC).as_ref().is_some_and(|s| s.compositor_capture)
}

/// Whether this process was given an `InstanceSpec` requesting viewport or focus hooks.
pub fn wants_hooks() -> bool {
    VIEWPORT_ACTIVE.load(Ordering::Relaxed) || FOCUS_SPOOF.load(Ordering::Relaxed)
}

/// Current virtual viewport size `(width, height)`, if active.
pub fn virtual_size() -> Option<(u32, u32)> {
    if !VIEWPORT_ACTIVE.load(Ordering::Relaxed) {
        return None;
    }
    let guard = crate::sys::lock(&SPEC);
    guard.as_ref().and_then(viewport_of)
}

/// Pure extraction of virtual `(width, height)` from an `InstanceSpec`: explicit
/// `virtual_width`/`virtual_height` win over `pane`'s dimensions.
pub fn viewport_of(spec: &InstanceSpec) -> Option<(u32, u32)> {
    let w = spec.virtual_width.or_else(|| spec.pane.map(|p| p.width))?;
    let h = spec.virtual_height.or_else(|| spec.pane.map(|p| p.height))?;
    (w > 0 && h > 0).then_some((w, h))
}

/// Records the game's primary rendering window (called from `video` on Present or device
/// creation). Marks `PRIMARY_DRAWN` so tentative window-creation hooks won't replace it.
pub fn note_game_window(hwnd: usize) {
    set_primary_window(hwnd, true);
}

fn set_primary_window(hwnd: usize, drawn: bool) {
    if hwnd != 0 {
        if drawn {
            PRIMARY_DRAWN.store(true, Ordering::Release);
        }
        let prev = PRIMARY_HWND.swap(hwnd, Ordering::Relaxed);
        if prev != hwnd && prev != 0 {
            log!("window: the game draws in window 0x{hwnd:x} now (0x{prev:x} before)");
        }
        if wants_hooks() && (prev == 0 || !RAW_SINKS_UPGRADED.load(Ordering::Relaxed)) {
            upgrade_registered_raw_input_sinks(hwnd as isize);
        }
        if prev != hwnd && FOCUS_SPOOF.load(Ordering::Relaxed) {
            keep_focus(hwnd);
        }
    }
}

/// Drops tracking for a destroyed window so a recycled HWND starts fresh and a new
/// window can claim `PRIMARY_HWND`.
fn forget_window(hwnd: usize) {
    if hwnd == 0 {
        return;
    }
    VIRTUAL_CAPTURE.with(|c| {
        if c.get() == hwnd as isize {
            c.set(0);
        }
    });
    crate::sys::lock(&CONTAINED_AT_CREATE).retain(|&x| x != hwnd);
    RAW_DEVNOTIFY_HWNDS.lock().retain(|&x| x != hwnd);
    if PRIMARY_HWND.compare_exchange(hwnd, 0, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
        PRIMARY_DRAWN.store(false, Ordering::Release);
    }
}

/// A game window whose window procedure is wrapped (`focus_proc`): the window, the
/// procedure it had, and whether it's a Unicode window (an ANSI one's procedure is
/// set and called through the ANSI calls, or its text messages come garbled).

pub fn update_spec(spec: InstanceSpec) {
    let pane = spec.pane;
    let slot = spec.slot;
    let had = wants_hooks();
    let before = virtual_size();
    apply_spec(spec);
    let mut size_changed = false;
    if let (Some(_), Some((w, h))) = (before, virtual_size())
        && before != Some((w, h))
    {
        size_changed = true;
        crate::video::pane_resized(w, h);
    }
    if wants_hooks() {
        install_loaded_user32();
        if !had {
            attach_late(slot);
        }
    }
    if let Some(pane) = pane {
        reposition_window_with(pane, size_changed);
    }
}

/// A spec that turned split screen on arrived while the game runs (not at its start):
/// what start-up would have done with it is done now, for what's already there.
fn attach_late(slot: u32) {
    peerparty_core::want_slot(slot);
    let primary = PRIMARY_HWND.load(Ordering::Relaxed);
    if primary != 0 {
        upgrade_registered_raw_input_sinks(primary as isize);
        if FOCUS_SPOOF.load(Ordering::Relaxed) {
            keep_focus(primary);
        }
    }
    if virtual_size().is_some()
        && let Some(kb) = module("kernelbase.dll")
        && let Ok(table) = unsafe { crate::sys::pe::exports(kb.cast()) }
    {
        let n = crate::screen_prefs::attach_kernelbase(&table.code);
        log!("screen kernelbase hooked {n} (split screen began while the game ran)");
    }
    if module("mmdevapi.dll").is_some() {
        crate::input::audio_loaded();
    }
    crate::video::attach_split_screen();
    log!("window: split screen began while the game ran: its window, raw input, saved screen size and audio were taken up now");
}

fn apply_spec(spec: InstanceSpec) {
    let vp = viewport_of(&spec);
    let spoof = spec.focus_spoof;
    let id = spec.id.0;
    let slot = spec.slot;
    *crate::sys::lock(&SPEC) = Some(spec);
    VIEWPORT_ACTIVE.store(vp.is_some(), Ordering::Release);
    FOCUS_SPOOF.store(spoof, Ordering::Release);
    log!(
        "window: instance {id} (slot {slot}) viewport={vp:?} focus_spoof={spoof}"
    );
}

/// Whether this copy is shown in a split-screen pane: it stays windowed, and the
/// monitor's mode is the session's, not the game's (video/fullscreen.rs).
pub fn in_pane() -> bool {
    current_pane().is_some()
}

/// A display mode change while this copy is in a pane, or one of several copies sharing
/// the screen (between panes too): it would change the monitor under every pane, so it
/// is answered as done and nothing changes. `None` passes it on.

fn enable_dpi_awareness() {
    static DONE: Once = Once::new();
    DONE.call_once(|| {
        if !crate::config::screen_on("dpi") {
            return;
        }
        type SetCtx = unsafe extern "system" fn(isize) -> i32;
        type SetAware = unsafe extern "system" fn() -> i32;
        const DPI_PER_MONITOR_V2: isize = -4;
        let Some(u32_mod) = module("user32.dll") else { return };
        if let Some(a) = proc_addr(u32_mod, c"SetProcessDpiAwarenessContext") {
            let f: SetCtx = unsafe { std::mem::transmute(a) };
            if unsafe { f(DPI_PER_MONITOR_V2) } != 0 {
                log!("window: enabled Per-Monitor V2 DPI awareness for this split-screen copy");
            }
            return;
        }
        if let Some(a) = proc_addr(u32_mod, c"SetProcessDPIAware") {
            let f: SetAware = unsafe { std::mem::transmute(a) };
            if unsafe { f() } != 0 {
                log!("window: enabled system DPI awareness for this split-screen copy");
            }
        }
    });
}

/// Hooks `user32.dll` exports during module watch if an `InstanceSpec` asked for them.
pub fn attach_user32(exports: &[Export]) -> usize {
    if !wants_hooks() {
        return 0;
    }
    enable_dpi_awareness();
    let mut n = 0;
    INSTALL.call_once(|| {
        n = hook_exports(exports);
    });
    n
}

fn install_loaded_user32() {
    enable_dpi_awareness();
    INSTALL.call_once(|| {
        let Some(u32_mod) = module("user32.dll") else { return };
        let n = crate::sys::detour::batch(|| arm_user32(&crate::sys::detour::Source::Loaded(&|s| proc_addr(u32_mod, s))));
        log!("window: hooked {n} user32 viewport/focus entry points");
    });
}

fn hook_exports(exports: &[Export]) -> usize {
    arm_user32(&crate::sys::detour::Source::Exports(exports))
}

/// The user32 hooks, from its export list or from the loaded module (once).
fn arm_user32(src: &crate::sys::detour::Source) -> usize {
    let mut n = 0;
    macro_rules! one {
        ($cell:expr, $sym:literal, $ty:ty, $detour:ident) => {
            n += crate::sys::detour::arm_from(src, &$cell, $sym, $detour as $ty, "window");
        };
    }
    one!(GET_METRICS, c"GetSystemMetrics", GetSystemMetricsFn, detour_get_system_metrics);
    one!(MONITOR_INFO_W, c"GetMonitorInfoW", GetMonitorInfoWFn, detour_get_monitor_info_w);
    one!(MONITOR_INFO_A, c"GetMonitorInfoA", GetMonitorInfoAFn, detour_get_monitor_info_a);
    one!(ENUM_DISP_W, c"EnumDisplaySettingsW", EnumDisplaySettingsWFn, detour_enum_display_w);
    one!(ENUM_DISP_A, c"EnumDisplaySettingsA", EnumDisplaySettingsAFn, detour_enum_display_a);
    one!(GET_FOREGROUND, c"GetForegroundWindow", GetForegroundWindowFn, detour_get_foreground);
    one!(SET_FOREGROUND, c"SetForegroundWindow", SetForegroundWindowFn, detour_set_foreground_window);
    one!(BRING_TO_TOP, c"BringWindowToTop", BringWindowToTopFn, detour_bring_window_to_top);
    one!(GET_ACTIVE, c"GetActiveWindow", GetActiveWindowFn, detour_get_active);
    one!(GET_FOCUS, c"GetFocus", GetFocusFn, detour_get_focus);
    one!(REGISTER_RAW_INPUT, c"RegisterRawInputDevices", RegisterRawInputDevicesFn, detour_register_raw_input);
    one!(CREATE_WINDOW_EX_W, c"CreateWindowExW", CreateWindowExWFn, detour_create_window_ex_w);
    one!(CREATE_WINDOW_EX_A, c"CreateWindowExA", CreateWindowExAFn, detour_create_window_ex_a);
    one!(CREATE_DIALOG_PARAM_W, c"CreateDialogParamW", CreateDialogParamWFn, detour_create_dialog_param_w);
    one!(CREATE_DIALOG_PARAM_A, c"CreateDialogParamA", CreateDialogParamAFn, detour_create_dialog_param_a);
    one!(CREATE_DIALOG_INDIRECT_PARAM_W, c"CreateDialogIndirectParamW", CreateDialogIndirectParamWFn, detour_create_dialog_indirect_param_w);
    one!(CREATE_DIALOG_INDIRECT_PARAM_A, c"CreateDialogIndirectParamA", CreateDialogIndirectParamAFn, detour_create_dialog_indirect_param_a);
    one!(SET_WINDOW_POS, c"SetWindowPos", SetWindowPosFn, detour_set_window_pos);
    one!(MOVE_WINDOW, c"MoveWindow", MoveWindowFn, detour_move_window);
    one!(SET_LONG_W, c"SetWindowLongW", SetWindowLongFn, detour_set_window_long_w);
    one!(SET_LONG_A, c"SetWindowLongA", SetWindowLongFn, detour_set_window_long_a);
    one!(SET_LONG_PTR_W, c"SetWindowLongPtrW", SetWindowLongPtrFn, detour_set_window_long_ptr_w);
    one!(SET_LONG_PTR_A, c"SetWindowLongPtrA", SetWindowLongPtrFn, detour_set_window_long_ptr_a);
    #[cfg(target_pointer_width = "64")]
    {
        one!(GET_LONG_PTR_W, c"GetWindowLongPtrW", GetWindowLongPtrFn, detour_get_window_long_ptr_w);
        one!(GET_LONG_PTR_A, c"GetWindowLongPtrA", GetWindowLongPtrFn, detour_get_window_long_ptr_a);
    }
    #[cfg(target_pointer_width = "32")]
    {
        one!(GET_LONG_PTR_W, c"GetWindowLongW", GetWindowLongPtrFn, detour_get_window_long_ptr_w);
        one!(GET_LONG_PTR_A, c"GetWindowLongA", GetWindowLongPtrFn, detour_get_window_long_ptr_a);
    }
    one!(SHOW_WINDOW, c"ShowWindow", ShowWindowFn, detour_show_window);
    one!(DESTROY_WINDOW, c"DestroyWindow", DestroyWindowFn, detour_destroy_window);
    one!(ENUM_DISP_EX_W, c"EnumDisplaySettingsExW", EnumDisplaySettingsExWFn, detour_enum_display_ex_w);
    one!(ENUM_DISP_EX_A, c"EnumDisplaySettingsExA", EnumDisplaySettingsExAFn, detour_enum_display_ex_a);
    one!(GET_METRICS_DPI, c"GetSystemMetricsForDpi", GetSystemMetricsForDpiFn, detour_get_system_metrics_for_dpi);
    one!(ENUM_MONITORS, c"EnumDisplayMonitors", EnumDisplayMonitorsFn, detour_enum_display_monitors);
    one!(TRANSLATE, c"TranslateMessage", TranslateMessageFn, detour_translate_message);
    one!(TRACK_MOUSE, c"TrackMouseEvent", TrackMouseEventFn, detour_track_mouse);
    one!(DISPATCH_W, c"DispatchMessageW", DispatchMessageWFn, detour_dispatch_w);
    one!(DISPATCH_A, c"DispatchMessageA", DispatchMessageWFn, detour_dispatch_a);
    one!(PEEK_MSG_W, c"PeekMessageW", PeekMessageFn, detour_peek_message_w);
    one!(PEEK_MSG_A, c"PeekMessageA", PeekMessageFn, detour_peek_message_a);
    one!(GET_MSG_W, c"GetMessageW", GetMessageFn, detour_get_message_w);
    one!(GET_MSG_A, c"GetMessageA", GetMessageFn, detour_get_message_a);
    one!(WINDOW_FROM_POINT, c"WindowFromPoint", WindowFromPointFn, detour_window_from_point);
    one!(CHILD_WINDOW_FROM_POINT, c"ChildWindowFromPoint", ChildWindowFromPointFn, detour_child_window_from_point);
    one!(CHILD_WINDOW_FROM_POINT_EX, c"ChildWindowFromPointEx", ChildWindowFromPointExFn, detour_child_window_from_point_ex);
    one!(REAL_CHILD_WINDOW_FROM_POINT, c"RealChildWindowFromPoint", ChildWindowFromPointFn, detour_real_child_window_from_point);
    one!(SET_CAPTURE, c"SetCapture", SetCaptureFn, detour_set_capture);
    one!(GET_CAPTURE, c"GetCapture", GetCaptureFn, detour_get_capture);
    one!(RELEASE_CAPTURE, c"ReleaseCapture", ReleaseCaptureFn, detour_release_capture);
    one!(CHANGE_DISPLAY_EX_W, c"ChangeDisplaySettingsExW", ChangeDisplayExFn, detour_change_display_ex_w);
    one!(CHANGE_DISPLAY_EX_A, c"ChangeDisplaySettingsExA", ChangeDisplayExFn, detour_change_display_ex_a);
    one!(CHANGE_DISPLAY_W, c"ChangeDisplaySettingsW", ChangeDisplayFn, detour_change_display_w);
    one!(CHANGE_DISPLAY_A, c"ChangeDisplaySettingsA", ChangeDisplayFn, detour_change_display_a);
    n + crate::pointer::arm(src) + crate::msghook::arm(src)
}


const POINT_ZERO: windows_sys::Win32::Foundation::POINT = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };

/// The game's window, once a frame or its creation has shown it (0 until then).
pub fn game_window() -> usize {
    PRIMARY_HWND.load(Ordering::Relaxed)
}

/// The game's window if it's still one (0 for none, or one destroyed): a focus call
/// answered with a dead window would send the game after nothing.
fn live_primary() -> isize {
    let h = PRIMARY_HWND.load(Ordering::Relaxed);
    if h != 0 && unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindow(h as HWND) } != 0 { h as isize } else { 0 }
}

/// Pure helper: whether a created or actively configured contained window `candidate`
/// should become `PRIMARY_HWND`. Never replaces a window already confirmed by graphics
/// (`drawn`) or a currently visible tentative window (`cur_visible`); replaces an absent
/// or still-hidden tentative window (e.g. a hidden startup log/helper window) once
/// `candidate` is visible or actively configured/shown/focused (`activating`).
pub fn should_promote_created(
    cur: usize,
    cur_visible: bool,
    drawn: bool,
    candidate: usize,
    candidate_visible: bool,
    activating: bool,
) -> bool {
    if candidate == 0 || candidate == cur {
        return false;
    }
    if cur == 0 {
        return true;
    }
    if drawn || cur_visible {
        return false;
    }
    candidate_visible || activating
}

fn record_contained_created(hwnd: usize) {
    use windows_sys::Win32::UI::WindowsAndMessaging::IsWindow;
    if hwnd == 0 {
        return;
    }
    let mut list = crate::sys::lock(&CONTAINED_AT_CREATE);
    if list.contains(&hwnd) {
        return;
    }
    if list.len() >= MAX_CONTAINED_TRACKED {
        list.retain(|&h| unsafe { IsWindow(h as HWND) } != 0);
    }
    if list.len() < MAX_CONTAINED_TRACKED {
        list.push(hwnd);
    }
}

/// Promotes a window previously contained at creation (`CONTAINED_AT_CREATE`) to
/// `PRIMARY_HWND` when the earlier tentative primary is still hidden and graphics hasn't
/// confirmed a rendering window yet.
fn maybe_promote_contained(h: isize) {
    let hwnd = h as usize;
    if hwnd == 0 || hwnd == PRIMARY_HWND.load(Ordering::Relaxed) || PRIMARY_DRAWN.load(Ordering::Acquire) {
        return;
    }
    if !crate::sys::lock(&CONTAINED_AT_CREATE).contains(&hwnd) {
        return;
    }
    let cur = live_primary() as usize;
    let cur_visible = cur != 0 && unsafe { IsWindowVisible(cur as HWND) } != 0;
    if should_promote_created(cur, cur_visible, false, hwnd, false, true) {
        if cur != 0 {
            log!("window: promoting contained window 0x{hwnd:x} over hidden earlier window 0x{cur:x}");
        }
        set_primary_window(hwnd, false);
    }
}

/// A window the game made was put in its pane: it's the game's window until a frame says
/// another is, replacing an earlier hidden helper window once a visible window opens,
/// without taking over from a visible or already-rendering window.
fn note_created_window(hwnd: usize, was_created_visible: bool) {
    record_contained_created(hwnd);
    let cur = live_primary() as usize;
    let cur_visible = cur != 0 && unsafe { IsWindowVisible(cur as HWND) } != 0;
    let drawn = PRIMARY_DRAWN.load(Ordering::Acquire);
    let cand_visible = was_created_visible || (hwnd != 0 && unsafe { IsWindowVisible(hwnd as HWND) } != 0);
    if should_promote_created(cur, cur_visible, drawn, hwnd, cand_visible, false) {
        if cur != 0 {
            log!("window: promoting visible window 0x{hwnd:x} over hidden earlier window 0x{cur:x}");
        }
        set_primary_window(hwnd, false);
    }
    if cand_visible && !was_created_visible {
        sink_behind_compositor(hwnd as isize);
    }
}

