//! Per-instance virtual viewport / resolution spoofing and focus spoofing for
//! multi-instance split-screen sessions, driven by `protocol::session::InstanceSpec`
//! (`PEERPARTY_INSTANCE` at start-up and live `HostMsg::Instance` updates).
//!
//! Opt-in: when no `InstanceSpec` asks for a virtual viewport or focus spoofing (normal
//! single-instance play), hooks either stay uninstalled or pass straight through after
//! a single atomic flag check.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, Once, OnceLock};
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
    crate::sys::lock(&CONTAINED_AT_CREATE).retain(|&x| x != hwnd);
    if PRIMARY_HWND.compare_exchange(hwnd, 0, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
        PRIMARY_DRAWN.store(false, Ordering::Release);
    }
}

/// A game window whose window procedure is wrapped (`focus_proc`): the window, the
/// procedure it had, and whether it's a Unicode window (an ANSI one's procedure is
/// set and called through the ANSI calls, or its text messages come garbled).
#[derive(Clone, Copy)]
struct Wrapped {
    hwnd: usize,
    old: usize,
    unicode: bool,
    /// Wrapped before it was shown: told it's active once it is (`tell_active_after_wrap`).
    owed_active: bool,
}

/// Every wrapped window, until it's destroyed (`WM_NCDESTROY`).
static WRAPPED: Mutex<Vec<Wrapped>> = Mutex::new(Vec::new());

/// More wrapped windows than this is a game making and dropping windows: the rest are
/// left alone.
const MAX_WRAPPED: usize = 64;

/// Wraps game window `hwnd`'s procedure so the focus losses Windows tells it about don't
/// reach it (`should_suppress_focus_loss`). The session's window takes the focus from
/// every copy; a copy told it lost it stops its menus taking input (Unity's UI ignores
/// the mouse and controllers then), though the game itself goes on.
fn keep_focus(hwnd: usize) {
    use windows_sys::Win32::UI::WindowsAndMessaging::IsWindowUnicode;
    let h = hwnd as HWND;
    {
        let w = crate::sys::lock(&WRAPPED);
        if w.iter().any(|x| x.hwnd == hwnd) {
            return;
        }
        if w.len() >= MAX_WRAPPED {
            drop(w);
            crate::log::throttled("window: wrapped full", 1, |_| log!("window: {MAX_WRAPPED} game windows wrapped already: window 0x{hwnd:x} is told of its focus losses"));
            return;
        }
    }
    let unicode = unsafe { IsWindowUnicode(h) } != 0;
    // The procedure is known before the window can call the wrapper.
    let old = unsafe { real_proc(h, unicode) };
    if old == 0 {
        return;
    }
    {
        let mut w = crate::sys::lock(&WRAPPED);
        if w.iter().any(|x| x.hwnd == hwnd) {
            return;
        }
        if w.len() >= MAX_WRAPPED {
            drop(w);
            crate::log::throttled("window: wrapped full", 1, |_| log!("window: {MAX_WRAPPED} game windows wrapped already: window 0x{hwnd:x} is told of its focus losses"));
            return;
        }
        w.push(Wrapped { hwnd, old: old as usize, unicode, owed_active: false });
    }
    let was = unsafe { set_real_proc(h, unicode, wrapper()) };
    {
        let mut w = crate::sys::lock(&WRAPPED);
        if was == 0 {
            w.retain(|x| x.hwnd != hwnd);
            return;
        }
        if let Some(x) = w.iter_mut().find(|x| x.hwnd == hwnd) {
            x.old = was as usize;
        }
    }
    log!("window: the game's window (0x{hwnd:x}, {}) isn't told when it loses the focus (split screen: every copy keeps it)", if unicode { "Unicode" } else { "ANSI" });
    tell_active_after_wrap(hwnd);
}

/// A window wrapped while it isn't in front may have lost the focus before the wrapper
/// was there (the session's window takes the front as the copy starts, often after the
/// session's own "you're active" went in), and an engine that keeps its own active flag
/// from those messages (XNA's `Game.IsActive`, set only by `WM_ACTIVATEAPP`) then ignores
/// its input for good. Told it's active once more: every loss from now on stops at the
/// wrapper, so this is the last word.
///
/// A window not shown yet hasn't had the focus, so it lost none, and its engine may still
/// be setting up: one that made its window hidden and pumps messages while it waits on
/// something else takes the gain as its cue to use what it hasn't made yet, and crashes.
/// Such a window is told once it's shown (`tell_active_owed`): Windows activates a window
/// as it shows it, so its engine is ready for that by then.
fn tell_active_after_wrap(hwnd: usize) {
    if FOCUS_SPOOF.load(Ordering::Relaxed) {
        tell_active_now_or_once_shown(hwnd);
    }
}

fn tell_active_now_or_once_shown(hwnd: usize) {
    if !owe_active_until_shown(hwnd) {
        tell_active_now(hwnd);
    }
}

/// Whether window `hwnd` is hidden, so it's told it's active once it's shown instead of
/// now (noted on its wrapped entry).
fn owe_active_until_shown(hwnd: usize) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible;
    if unsafe { IsWindowVisible(hwnd as HWND) } != 0 {
        return false;
    }
    let mut w = crate::sys::lock(&WRAPPED);
    let Some(x) = w.iter_mut().find(|x| x.hwnd == hwnd) else { return false };
    x.owed_active = true;
    drop(w);
    log!("window: the game's window 0x{hwnd:x} isn't shown yet as it's wrapped: it's told it's active once it is");
    true
}

/// After window `h` handled a message: a window owed the gain of the focus that's shown
/// now is told it (once).
fn tell_active_owed(h: usize) {
    use windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible;
    if unsafe { IsWindowVisible(h as HWND) } == 0 {
        return;
    }
    {
        let mut w = crate::sys::lock(&WRAPPED);
        let Some(x) = w.iter_mut().find(|x| x.hwnd == h && x.owed_active) else { return };
        x.owed_active = false;
    }
    tell_active_now(h);
}

fn tell_active_now(hwnd: usize) {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    let front = GET_FOREGROUND.get().map_or_else(|| unsafe { GetForegroundWindow() } as isize, |h| unsafe { h.call() }) as usize;
    let Some(posted) = post_active_unless_front(hwnd, front) else { return };
    log!(
        "window: the game's window 0x{hwnd:x} isn't in front as it's wrapped (0x{front:x} is): {} (a focus loss before the wrapper may have reached it)",
        if posted { "told it's active again" } else { "telling it it's active failed" }
    );
}

/// Posts window `hwnd` the gain of the focus (what the session's window posts a pane it
/// activates) unless it's the window in front (`front`). None when it is; else whether
/// every message went.
fn post_active_unless_front(hwnd: usize, front: usize) -> Option<bool> {
    use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;
    if front == hwnd {
        return None;
    }
    let h = hwnd as HWND;
    Some(unsafe { PostMessageW(h, WM_ACTIVATEAPP, 1, 0) != 0 && PostMessageW(h, WM_ACTIVATE, 1, 0) != 0 && PostMessageW(h, WM_SETFOCUS, 0, 0) != 0 })
}

#[cfg(target_pointer_width = "64")]
use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowLongPtrA as get_window_long_ptr_a, GetWindowLongPtrW as get_window_long_ptr_w, SetWindowLongPtrA as set_window_long_ptr_a, SetWindowLongPtrW as set_window_long_ptr_w};
#[cfg(target_pointer_width = "32")]
use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowLongA as get_window_long_ptr_a, GetWindowLongW as get_window_long_ptr_w, SetWindowLongA as set_window_long_ptr_a, SetWindowLongW as set_window_long_ptr_w};

type Proc = unsafe extern "system" fn(HWND, u32, usize, isize) -> isize;

fn wrapper() -> isize {
    focus_proc as Proc as usize as isize
}

/// Window `h`'s procedure as Windows has it, past PeerParty's hooks on the calls.
unsafe fn real_proc(h: HWND, unicode: bool) -> isize {
    match (if unicode { &GET_LONG_PTR_W } else { &GET_LONG_PTR_A }).get() {
        Some(d) => unsafe { d.call(h as isize, GWLP_WNDPROC) },
        None => unsafe { (if unicode { get_window_long_ptr_w(h, GWLP_WNDPROC) } else { get_window_long_ptr_a(h, GWLP_WNDPROC) }) as isize },
    }
}

/// Sets window `h`'s procedure past PeerParty's hooks on the call; the one it had.
unsafe fn set_real_proc(h: HWND, unicode: bool, v: isize) -> isize {
    #[cfg(target_pointer_width = "64")]
    let hook = (if unicode { &SET_LONG_PTR_W } else { &SET_LONG_PTR_A }).get().map(|d| unsafe { d.call(h as isize, GWLP_WNDPROC, v) });
    #[cfg(target_pointer_width = "32")]
    let hook = (if unicode { &SET_LONG_W } else { &SET_LONG_A }).get().map(|d| unsafe { d.call(h as isize, GWLP_WNDPROC, v as i32) as isize });
    hook.unwrap_or_else(|| unsafe { (if unicode { set_window_long_ptr_w(h, GWLP_WNDPROC, v as _) } else { set_window_long_ptr_a(h, GWLP_WNDPROC, v as _) }) as isize })
}

/// What the game reads as wrapped window `h`'s procedure (`unicode`: through the W call):
/// the one the wrapper calls, as if PeerParty's weren't there; None for Windows' answer.
/// A game that sees the wrapper and sets its own procedure in front, keeping the wrapper
/// to call on, makes a loop: the wrapper calls the window's first procedure, which is the
/// game's again (SDL2 subclasses so a window whose procedure isn't its own after
/// CreateWindowEx), until the stack runs out.
fn proc_seen_by_game(h: isize, unicode: bool) -> Option<isize> {
    let x = crate::sys::lock(&WRAPPED).iter().find(|x| x.hwnd == h as usize).copied()?;
    if x.unicode != unicode {
        // The other character set's GetWindowLongPtr returns a Windows conversion handle,
        // not a raw WNDPROC. Keep the focus wrapper in place and let Windows return its
        // conversion handle to `focus_proc` rather than unwrapping the window: system
        // libraries (such as DirectInput) read GWLP_WNDPROC through the Unicode API on
        // ANSI game windows without intending to disable focus suppression.
        crate::log::throttled("window: cross-charset proc read", 1, |_| {
            log!(
                "window: window 0x{:x}'s procedure was read through the {} calls: PeerParty's focus wrapper stays in place",
                x.hwnd,
                if x.unicode { "ANSI" } else { "Unicode" }
            );
        });
        return None;
    }
    if unsafe { real_proc(h as HWND, unicode) } != wrapper() {
        return None;
    }
    Some(x.old as isize)
}

/// The game setting wrapped window `h`'s procedure to `v`: the wrapper stays in front and
/// calls `v` from now on; the procedure the game had read before (None: Windows sets it).
fn proc_set_by_game(h: isize, unicode: bool, v: isize) -> Option<isize> {
    let x = crate::sys::lock(&WRAPPED).iter().find(|x| x.hwnd == h as usize).copied()?;
    if x.unicode != unicode {
        // Let Windows install the other-charset subclass in front of `focus_proc` and
        // return its conversion handle to `focus_proc`; `focus_proc` stays in the chain
        // and still suppresses focus losses before `x.old` sees them.
        crate::log::throttled("window: cross-charset proc set", 1, |_| {
            log!(
                "window: window 0x{:x}'s procedure was set through the {} calls: set in front while PeerParty's focus wrapper stays in the chain",
                x.hwnd,
                if x.unicode { "ANSI" } else { "Unicode" }
            );
        });
        return None;
    }
    // Something set its procedure past these hooks: the wrapper isn't in front to stay.
    if unsafe { real_proc(h as HWND, unicode) } != wrapper() {
        crate::log::throttled("window: wrapper not in front", 1, |_| {
            log!("window: the game sets window 0x{h:x}'s procedure while PeerParty's focus wrapper isn't the one in front: set as asked");
        });
        return None;
    }
    if v == 0 {
        return None;
    }
    if v == wrapper() {
        return Some(x.old as isize);
    }
    let mut w = crate::sys::lock(&WRAPPED);
    let e = w.iter_mut().find(|e| e.hwnd == h as usize)?;
    let prev = std::mem::replace(&mut e.old, v as usize);
    drop(w);
    crate::log::throttled("window: game set proc", 3, |_| {
        log!("window: the game set window 0x{h:x}'s procedure (0x{prev:x} -> 0x{v:x}); PeerParty's focus wrapper stays in front and calls it");
    });
    Some(prev as isize)
}

thread_local! {
    /// The message (window, message, wparam, lparam) this thread's innermost `focus_proc`
    /// is handing to the procedure it wraps.
    static FORWARDING: std::cell::Cell<(usize, u32, usize, isize)> = const { std::cell::Cell::new((0, 0, 0, 0)) };
    /// Inside `focus_proc`'s synthetic `WM_SETCURSOR` dispatch, so nested messages don't
    /// re-enter it.
    static IN_SYNTH_SETCURSOR: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

const WM_DESTROY: u32 = 0x0002;
const WM_MOVE: u32 = 0x0003;
const WM_SETFOCUS: u32 = 0x0007;
const WM_SETCURSOR: u32 = 0x0020;
const WM_NCDESTROY: u32 = 0x0082;
const WM_INPUT: u32 = 0x00FF;
const WM_KEYUP: u32 = 0x0101;
const WM_SYSKEYUP: u32 = 0x0105;
const WM_MOUSEMOVE: u32 = 0x0200;
const HTCLIENT: usize = 1;
const RIM_INPUT: usize = 0;
const RIM_INPUTSINK: usize = 1;

/// Pure helper: strips PeerParty's `FORWARDED_KEY` marker (bit 25, already consumed by
/// `detour_translate_message`) from forwarded key messages before they reach the game's
/// window procedure, so engines inspecting `lParam` bitfields see the original Win32 value.
pub fn clean_forwarded_key_lparam(msg: u32, lparam: isize, focus_spoof: bool) -> isize {
    if focus_spoof && matches!(msg, WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP) {
        lparam & !peerparty_protocol::session::FORWARDED_KEY
    } else {
        lparam
    }
}

/// Pure helper: rewrites `WM_INPUT`'s `wParam` from `RIM_INPUTSINK` (1) to `RIM_INPUT` (0)
/// while `focus_spoof` is enabled, so games whose Raw Input registrations were upgraded to
/// `RIDEV_INPUTSINK` still treat delivered reports as foreground input.
pub fn spoof_raw_input_wparam(msg: u32, wparam: usize, focus_spoof: bool) -> usize {
    if focus_spoof && msg == WM_INPUT && (wparam & 0xff) == RIM_INPUTSINK {
        (wparam & !0xff) | RIM_INPUT
    } else {
        wparam
    }
}

#[cfg(test)]
pub(crate) fn wrap_window_for_test(hwnd: usize) {
    keep_focus(hwnd);
}

#[cfg(test)]
pub(crate) fn is_wrapped_for_test(hwnd: usize) -> bool {
    crate::sys::lock(&WRAPPED).iter().any(|x| x.hwnd == hwnd)
}

unsafe extern "system" fn focus_proc(h: HWND, m: u32, w: usize, l: isize) -> isize {
    use windows_sys::Win32::UI::WindowsAndMessaging::{CallWindowProcA, CallWindowProcW, DefWindowProcA, DefWindowProcW, WNDPROC};
    let me = crate::sys::lock(&WRAPPED).iter().find(|x| x.hwnd == h as usize).copied();
    let (old, unicode) = me.map_or((0, true), |x| (x.old, x.unicode));
    // The procedure it wraps handing the same message back: one that holds the wrapper as
    // its own previous procedure (set past PeerParty's hooks). Windows' default answers
    // it, where calling on would go round until the stack runs out.
    if FORWARDING.with(|f| f.get()) == (h as usize, m, w, l) {
        crate::log::throttled("window: proc loop", 1, |_| {
            log!("window: window 0x{:x}'s procedure handed message 0x{m:x} back to PeerParty's focus wrapper that gave it; Windows' default answers it (the game's procedure holds the wrapper as its previous one)", h as usize);
        });
        return unsafe { if unicode { DefWindowProcW(h, m, w, l) } else { DefWindowProcA(h, m, w, l) } };
    }
    if should_suppress_focus_loss(m, w, FOCUS_SPOOF.load(Ordering::Relaxed)) {
        static TOLD: AtomicBool = AtomicBool::new(false);
        if !TOLD.swap(true, Ordering::Relaxed) {
            log!("window: a focus loss (message 0x{m:x}) didn't reach the game");
        }
        // WM_NCACTIVATE's answer lets the frame go inactive: TRUE, as if drawn.
        return isize::from(m == WM_NCACTIVATE);
    }
    struct ForwardingGuard((usize, u32, usize, isize));
    impl Drop for ForwardingGuard {
        fn drop(&mut self) {
            FORWARDING.with(|f| f.set(self.0));
        }
    }
    struct SynthCursorGuard(bool);
    impl Drop for SynthCursorGuard {
        fn drop(&mut self) {
            if !self.0 {
                let _ = crate::input::end_synth_setcursor();
            }
            IN_SYNTH_SETCURSOR.with(|f| f.set(false));
        }
    }
    let call = |m: u32, w: usize, l: isize| -> isize {
        if old == 0 {
            return unsafe { if unicode { DefWindowProcW(h, m, w, l) } else { DefWindowProcA(h, m, w, l) } };
        }
        let proc: WNDPROC = unsafe { std::mem::transmute::<usize, WNDPROC>(old) };
        let _guard = ForwardingGuard(FORWARDING.with(|f| f.replace((h as usize, m, w, l))));
        unsafe { if unicode { CallWindowProcW(proc, h, m, w, l) } else { CallWindowProcA(proc, h, m, w, l) } }
    };
    let mut w = w;
    let mut l = l;
    // Where the window really is, also in the `WM_MOVE` `tell_true_place` posted (its
    // place may have changed since).
    if m == WM_MOVE {
        crate::sys::lock(&MOVE_TELL).owed = None;
        if contained(h as isize).is_some()
            && let Some(o) = client_origin(h as isize)
        {
            l = move_lparam(o);
        }
    }
    let spoof = FOCUS_SPOOF.load(Ordering::Relaxed);
    if spoof && m == WM_MOUSEMOVE {
        l = crate::input::on_forwarded_mouse_move(h as isize, l);
    }
    let marked_key = spoof && matches!(m, WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP) && l & peerparty_protocol::session::FORWARDED_KEY != 0;
    let clean_l = clean_forwarded_key_lparam(m, l, spoof);
    if clean_l != l {
        l = clean_l;
        crate::log::throttled("window: forwarded key clean", 1, |_| {
            log!("window: cleared FORWARDED_KEY mark before delivering forwarded key message to window 0x{:x}", h as usize);
        });
    }
    let spoof_w = spoof_raw_input_wparam(m, w, spoof);
    if spoof_w != w {
        w = spoof_w;
        crate::log::throttled("window: wm_input foreground", 1, |_| {
            log!("window: rewrote WM_INPUT wParam from RIM_INPUTSINK to RIM_INPUT on window 0x{:x}", h as usize);
        });
    }
    // Windows runs a game's own keyboard and mouse hooks (`WH_KEYBOARD`, `WH_MOUSE`) only
    // for input it takes from the devices, never for what the session posts: they get the
    // forwarded input here, as they would have played alone (msghook.rs). A mouse message
    // while one of this process's windows is the real one in front may be the device's
    // own, which Windows handed them already.
    if spoof {
        let took = if marked_key {
            crate::msghook::forwarded_key(w, l)
        } else if crate::msghook::is_mouse_message(m) && crate::msghook::any() && !real_foreground_is_ours() {
            crate::msghook::forwarded_mouse(h as isize, m, w, l)
        } else {
            false
        };
        if took {
            return 0;
        }
    }
    // The game's window sits behind the session's, so Windows never sends it WM_SETCURSOR.
    // Synthesize it right before forwarded mouse moves and button presses (just as Windows
    // does), so engines that set their cursor in WM_SETCURSOR or via WNDCLASS.hCursor
    // update the session's hardware pointer immediately. Skip on WM_MOUSEMOVE while the
    // game is already hiding or recentering its cursor (3D camera aim) to avoid redundant
    // synchronous WndProc re-entry on every mouse packet.
    if spoof
        && matches!(m, WM_MOUSEMOVE | 0x0201 | 0x0203 | 0x0204 | 0x0206 | 0x0207 | 0x0209 | 0x020B | 0x020D)
        && !(m == WM_MOUSEMOVE && crate::input::cursor_suppressed())
        && !IN_SYNTH_SETCURSOR.with(|f| f.replace(true))
    {
        let mut guard = SynthCursorGuard(false);
        crate::input::begin_synth_setcursor();
        let sc_l = (HTCLIENT | ((m as usize & 0xffff) << 16)) as isize;
        let _ = call(WM_SETCURSOR, h as usize, sc_l);
        let called_set_cursor = crate::input::end_synth_setcursor();
        guard.0 = true;
        drop(guard);
        if !called_set_cursor {
            let cur = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetCursor() } as isize;
            if cur != 0 {
                crate::input::observe_thread_cursor(cur);
            } else {
                crate::log::throttled("window: setcursor none", 1, |_| {
                    log!("window: the game's window 0x{:x} answered WM_SETCURSOR without setting a cursor, and its thread has none: the session's pointer is left as it is over its pane", h as usize);
                });
            }
        }
    }
    // A game that took the mouse as pointer messages gets the forwarded mouse as those
    // (pointer.rs).
    if let Some(msgs) = crate::pointer::convert(h, m, w, l) {
        let mut rc = 0;
        for (m, w, l, p) in msgs {
            crate::pointer::show(p);
            rc = call(m, w, l);
        }
        return rc;
    }
    if m == WM_DESTROY || m == WM_NCDESTROY {
        // Release PeerParty's swap chain COM refs before the game's destroy handler tears
        // down its graphics device.
        crate::video::window_destroyed(h as usize);
    }
    if spoof && m == WM_ACTIVATEAPP && w != 0 {
        crate::log::throttled("window: activateapp", 1, |_| {
            log!("window: the game's window 0x{:x} is told it's the active program (WM_ACTIVATEAPP)", h as usize);
        });
    }
    let _focus_gain = (spoof && ((m == WM_ACTIVATE && (w & 0xffff) != 0) || m == WM_SETFOCUS)).then(crate::input::suppress_focus_click_buttons);
    let rc = call(m, w, l);
    if me.is_some_and(|x| x.owed_active) {
        tell_active_owed(h as usize);
    }
    if m == WM_NCDESTROY {
        // The window's last message: its entry goes (a later window may get its handle).
        crate::sys::lock(&WRAPPED).retain(|x| x.hwnd != h as usize);
        forget_window(h as usize);
        crate::video::window_destroyed(h as usize);
    }
    rc
}

/// Pure helper: adds `RIDEV_INPUTSINK` to keyboard, mouse and controller (joystick,
/// gamepad, multi-axis) raw input registrations in a split-screen session so engines
/// using Raw Input (such as Unity's New Input System) still receive `WM_INPUT` while
/// the PeerParty compositor holds Win32 foreground.
pub fn upgrade_raw_input_device(dev: &mut RawInputDevice, fallback_hwnd: isize) -> bool {
    if dev.usage_page != HID_USAGE_PAGE_GENERIC
        || !matches!(
            dev.usage,
            HID_USAGE_GENERIC_MOUSE | HID_USAGE_GENERIC_KEYBOARD | HID_USAGE_GENERIC_JOYSTICK | HID_USAGE_GENERIC_GAMEPAD | HID_USAGE_GENERIC_MULTI_AXIS
        )
        || (dev.flags & RIDEV_REMOVE) != 0
    {
        return false;
    }
    if dev.hwnd_target == 0 && fallback_hwnd != 0 {
        dev.hwnd_target = fallback_hwnd;
    }
    if dev.hwnd_target == 0 || (dev.flags & RIDEV_INPUTSINK) != 0 {
        return false;
    }
    // Windows refuses INPUTSINK beside these (the whole registration fails, and the game
    // gets no raw input at all): capturing the mouse needs the foreground anyway, and
    // EXINPUTSINK is the weaker form of the same.
    dev.flags &= !(RIDEV_CAPTUREMOUSE | RIDEV_EXINPUTSINK);
    dev.flags |= RIDEV_INPUTSINK;
    true
}

/// `PEERPARTY_SKIP=input` takes the input layer out: background Raw Input with it, which
/// without the layer's filtering hands every pane every player's keys and controllers.
fn sinks_skipped() -> bool {
    let skipped = crate::net::skip("input") || crate::net::skip("padblock");
    if skipped {
        crate::log::throttled("window: sinks skipped", 1, |_| {
            log!("window: PEERPARTY_SKIP=input: Raw Input stays foreground-only (no RIDEV_INPUTSINK)");
        });
    }
    skipped
}

fn upgrade_registered_raw_input_sinks(fallback_hwnd: isize) {
    if sinks_skipped() {
        return;
    }
    let Some(u32_mod) = module("user32.dll") else { return };
    let Some(get_addr) = proc_addr(u32_mod, c"GetRegisteredRawInputDevices") else { return };
    type GetRegisteredFn = unsafe extern "system" fn(*mut RawInputDevice, *mut u32, u32) -> u32;
    let get_registered: GetRegisteredFn = unsafe { std::mem::transmute(get_addr) };
    let cb = std::mem::size_of::<RawInputDevice>() as u32;
    let mut count = 0u32;
    let rc = unsafe { get_registered(std::ptr::null_mut(), &mut count, cb) };
    if rc == u32::MAX || count == 0 {
        return;
    }
    let mut devs = vec![RawInputDevice { usage_page: 0, usage: 0, flags: 0, hwnd_target: 0 }; count as usize];
    let got = unsafe { get_registered(devs.as_mut_ptr(), &mut count, cb) };
    if got == u32::MAX || got == 0 {
        return;
    }
    devs.truncate(got as usize);
    let mut changed = Vec::new();
    for mut d in devs {
        if upgrade_raw_input_device(&mut d, fallback_hwnd) {
            changed.push(d);
        }
    }
    if changed.is_empty() {
        RAW_SINKS_UPGRADED.store(true, Ordering::Relaxed);
        return;
    }
    let ok = if let Some(h) = REGISTER_RAW_INPUT.get() {
        unsafe { h.call(changed.as_ptr(), changed.len() as u32, cb) }
    } else if let Some(reg_addr) = proc_addr(u32_mod, c"RegisterRawInputDevices") {
        let reg: RegisterRawInputDevicesFn = unsafe { std::mem::transmute(reg_addr) };
        unsafe { reg(changed.as_ptr(), changed.len() as u32, cb) }
    } else {
        0
    };
    if ok != 0 {
        RAW_SINKS_UPGRADED.store(true, Ordering::Relaxed);
        log!("window: enabled RIDEV_INPUTSINK on {} raw input device(s)", changed.len());
    }
}

/// Applies a new or updated `InstanceSpec` (from env or live `HostMsg::Instance`),
/// installing user32 detours lazily if needed and repositioning the game window when a
/// pane is specified.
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
fn keep_display_mode(mode: usize) -> Option<i32> {
    let pane = in_pane();
    if !pane && !FOCUS_SPOOF.load(Ordering::Relaxed) {
        return None;
    }
    if !crate::config::screen_on("windowed") {
        return None;
    }
    if mode != 0 && !TOLD_DISPLAY_MODE.swap(true, Ordering::Relaxed) {
        log!(
            "window: the game changes the display mode (fullscreen): left as it is, as this copy {}",
            if pane { "is in a pane" } else { "shares the screen with other copies (it has no pane right now)" }
        );
    }
    // DISP_CHANGE_SUCCESSFUL.
    Some(0)
}

/// The screen size the user32 screen calls answer (`virtual_size`), unless a graphics
/// driver asks: it gets the real one. A driver told the pane's size finds the game's
/// borderless window covering "the whole monitor" and takes the display for it as
/// fullscreen, drawing straight to the screen (zoomed, over every window including the
/// session's and the Start menu, and unseen by screen captures).
pub(crate) fn screen_for_caller() -> Option<(u32, u32)> {
    let size = virtual_size()?;
    (!from_graphics_driver() && crate::config::screen_on("screen_size")).then_some(size)
}

/// The size the display mode lists (DXGI's, Direct3D 9's, user32's) are made of in a
/// pane: as `screen_for_caller`, for `modes`.
pub(crate) fn modes_for_caller() -> Option<(u32, u32)> {
    let size = virtual_size()?;
    (!from_graphics_driver() && crate::config::screen_on("modes")).then_some(size)
}

/// What a module calling the screen calls is: Windows' own and PeerParty's are looked
/// past, to the module that called them.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Caller {
    Passed,
    Driver,
    Other,
}

/// Modules looked at by `from_graphics_driver`, by base.
static CALLERS: Mutex<Vec<(usize, Caller)>> = Mutex::new(Vec::new());

/// Whether the call being answered comes from a graphics driver's module (one installed
/// in Windows' driver store, such as the OpenGL driver a game loads through
/// opengl32.dll), past PeerParty's and Windows' own modules on the stack.
#[inline(never)]
fn from_graphics_driver() -> bool {
    use windows_sys::Win32::System::LibraryLoader::{GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleHandleExW};
    let mut frames = [std::ptr::null_mut(); 12];
    let n = unsafe { windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace(1, frames.len() as u32, frames.as_mut_ptr(), std::ptr::null_mut()) } as usize;
    let owner = |addr: usize| {
        let mut m = std::ptr::null_mut();
        let flags = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
        (unsafe { GetModuleHandleExW(flags, addr as *const u16, &mut m) } != 0).then_some(m as usize)
    };
    let ours = owner(from_graphics_driver as *const () as usize);
    for &f in &frames[..n.min(frames.len())] {
        // Code outside any module (a game's generated code, another program's patch).
        let Some(m) = owner(f as usize) else { return false };
        let kind = if Some(m) == ours { Caller::Passed } else { caller_kind(m) };
        match kind {
            Caller::Passed => continue,
            Caller::Driver => return true,
            Caller::Other => return false,
        }
    }
    false
}

fn caller_kind(m: usize) -> Caller {
    if let Some(&(_, k)) = crate::sys::lock(&CALLERS).iter().find(|(b, _)| *b == m) {
        return k;
    }
    let mut buf = [0u16; 520];
    let len = unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW(m as _, buf.as_mut_ptr(), buf.len() as u32) } as usize;
    let path = String::from_utf16_lossy(&buf[..len]).to_ascii_lowercase();
    let system = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into()).to_ascii_lowercase();
    let kind = if path.contains(r"\driverstore\") {
        Caller::Driver
    } else if path.starts_with(&format!(r"{system}\system32\")) || path.starts_with(&format!(r"{system}\syswow64\")) {
        Caller::Passed
    } else {
        Caller::Other
    };
    if kind == Caller::Driver {
        let name = path.rsplit('\\').next().unwrap_or(&path).to_string();
        log!("window: {name} (a graphics driver) asks for the screen's size: it's told the real one, not the pane's (told the pane's, it takes the display for the game's window as fullscreen)");
    }
    let mut c = crate::sys::lock(&CALLERS);
    if c.len() < 256 {
        c.push((m, kind));
    }
    kind
}

/// Current pane rectangle, if a split-screen session assigned one.
fn current_pane() -> Option<PaneRect> {
    if !VIEWPORT_ACTIVE.load(Ordering::Relaxed) {
        return None;
    }
    let guard = crate::sys::lock(&SPEC);
    guard.as_ref().and_then(|s| s.pane).filter(|p| p.width > 0 && p.height > 0)
}

/// Finds this process's biggest visible unowned top-level window when `PRIMARY_HWND`
/// hasn't been reported by graphics hooks yet.
/// A standard dialog box (Windows' dialog class: a message box, a start-up prompt): the
/// session puts it over the pane at its own size; it's never the game's window.
fn is_dialog(h: HWND) -> bool {
    let mut class = [0u16; 16];
    let n = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetClassNameW(h, class.as_mut_ptr(), class.len() as i32) }.max(0) as usize;
    class[..n] == *wide("#32770").strip_suffix(&[0]).unwrap_or_default()
}

fn find_own_window() -> usize {
    struct Find {
        pid: u32,
        best: HWND,
        area: i64,
    }
    unsafe extern "system" fn each(h: HWND, l: isize) -> i32 {
        let f = unsafe { &mut *(l as *mut Find) };
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(h, &mut pid) };
        if pid != f.pid || unsafe { IsWindowVisible(h) } == 0 || !unsafe { GetWindow(h, GW_OWNER) }.is_null() || is_dialog(h) {
            return 1;
        }
        let mut r: RECT = unsafe { std::mem::zeroed() };
        if unsafe { GetClientRect(h, &mut r) } == 0 {
            return 1;
        }
        let (w, h_px) = (i64::from(r.right) - i64::from(r.left), i64::from(r.bottom) - i64::from(r.top));
        if w <= 100 || h_px <= 100 {
            return 1;
        }
        let area = w.saturating_mul(h_px);
        if area > f.area {
            f.area = area;
            f.best = h;
        }
        1
    }
    let mut f = Find { pid: unsafe { GetCurrentProcessId() }, best: std::ptr::null_mut(), area: 0 };
    unsafe { EnumWindows(Some(each), &mut f as *mut Find as isize) };
    f.best as usize
}

/// The pane the game's window is to be put in next (`reposition_window`), whether a live
/// pane resize should also bracket `SetWindowPos` with `WM_ENTERSIZEMOVE`/`WM_EXITSIZEMOVE`,
/// and whether a thread is doing it.
static PENDING_PANE: Mutex<Option<(PaneRect, bool)>> = Mutex::new(None);
static REPOSITIONING: AtomicBool = AtomicBool::new(false);

/// Puts the game's window in `pane`, on a thread of its own: the calls wait on the
/// game's window thread, and the one asking (the session's connection) mustn't wait on
/// a game busy loading or holding a lock its window thread wants. Panes asked for while
/// one is being done: the last one is done next.
fn reposition_window(pane: PaneRect) {
    reposition_window_with(pane, false);
}

fn reposition_window_with(pane: PaneRect, notify_resize: bool) {
    if pane.width == 0 || pane.height == 0 {
        return;
    }
    {
        let mut g = crate::sys::lock(&PENDING_PANE);
        let keep_notify = g.is_some_and(|(_, n)| n);
        *g = Some((pane, notify_resize || keep_notify));
    }
    if REPOSITIONING.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new().name("peerparty-pane".into()).spawn(|| {
        loop {
            loop {
                let Some((p, notify)) = crate::sys::lock(&PENDING_PANE).take() else { break };
                put_in_pane(p, notify);
            }
            REPOSITIONING.store(false, Ordering::Release);
            // One asked for between the last look and the flag going down.
            if crate::sys::lock(&PENDING_PANE).is_none() || REPOSITIONING.swap(true, Ordering::AcqRel) {
                break;
            }
        }
    });
    if spawned.is_err() {
        REPOSITIONING.store(false, Ordering::Release);
        let pending = crate::sys::lock(&PENDING_PANE).take();
        if let Some((p, notify)) = pending {
            put_in_pane(p, notify);
        }
    }
}

/// Restores a contained split-screen game window to the taskbar if the session's
/// compositor process goes away while the game is still running (otherwise the game
/// stays trapped as a `WS_EX_TOOLWINDOW` with no taskbar button or Alt+Tab entry).
pub fn restore_from_compositor() {
    if !VIEWPORT_ACTIVE.swap(false, Ordering::AcqRel) {
        return;
    }
    FOCUS_SPOOF.store(false, Ordering::Release);
    let mut hwnd = live_primary() as usize;
    if hwnd == 0 {
        hwnd = find_own_window();
    }
    if hwnd == 0 {
        return;
    }
    let h = hwnd as HWND;
    unsafe {
        use windows_sys::Win32::UI::WindowsAndMessaging::{SWP_ASYNCWINDOWPOS, SWP_NOMOVE, SWP_NOSIZE, ShowWindowAsync};
        let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
        let want_ex = (ex & !(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE)) | WS_EX_APPWINDOW;
        let toggle = IsWindowVisible(h) != 0 && ((ex & WS_EX_TOOLWINDOW) != 0 || (ex & WS_EX_APPWINDOW) == 0);
        if toggle {
            ShowWindowAsync(h, SW_HIDE);
        }
        if want_ex != ex {
            SetWindowLongW(h, GWL_EXSTYLE, want_ex as i32);
        }
        SetWindowPos(h, std::ptr::null_mut(), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED | SWP_ASYNCWINDOWPOS);
        if toggle {
            ShowWindowAsync(h, SW_SHOWNOACTIVATE);
        }
    }
    log!("window: the session's window went away: restored taskbar visibility for game window 0x{hwnd:x}");
}

/// Re-applies the game window's pane placement and size asynchronously on the pane thread
/// (for example when an exclusive-fullscreen swap chain adopts a non-pane backbuffer size
/// or returns to the pane's size).
pub(crate) fn sync_window_size() {
    if let Some(pane) = current_pane() {
        reposition_window(pane);
    }
}

/// A size as Win32 takes it: past i32's range, its largest.
fn clamp_i32(v: u32) -> i32 {
    i32::try_from(v).unwrap_or(i32::MAX)
}

/// Pure helper: the client size a contained window should keep inside `pane`. Normally
/// the pane itself; if the game draws frames of another size `exclusive` (an
/// exclusive-fullscreen backbuffer, or a borderless window's stretched frames,
/// video/fullscreen.rs `frame_window_size`), keeping the window at that size keeps
/// `GetClientRect`, `WM_MOUSEMOVE` and `GetCursorPos` 1:1 with the game's render/UI
/// coordinates instead of stretching them apart.
pub(crate) fn target_window_size(pane: PaneRect, exclusive: Option<(u32, u32)>) -> (i32, i32) {
    match exclusive {
        Some((w, h)) if w >= 320 && h >= 200 => (clamp_i32(w), clamp_i32(h)),
        _ => (clamp_i32(pane.width), clamp_i32(pane.height)),
    }
}

fn put_in_pane(pane: PaneRect, notify_resize: bool) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        HWND_NOTOPMOST, PostMessageW, SWP_ASYNCWINDOWPOS, SWP_NOMOVE, SWP_NOSIZE,
        SendNotifyMessageW, ShowWindowAsync, WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE, WS_EX_TOPMOST,
    };
    let mut hwnd = live_primary() as usize;
    if hwnd == 0 {
        hwnd = find_own_window();
        if hwnd != 0 {
            // Made too small to be contained (a window sized to its resolution after it's
            // made): not seen being made, so taken up as the game's window here, focus
            // wrapper included, or it's told of every focus loss and never asked for its
            // cursor (WM_SETCURSOR), and the session's pointer shows over its own.
            log!("window: the game's window 0x{hwnd:x} was found in the process's windows (it wasn't contained as it was made): it's the game's window now");
            set_primary_window(hwnd, false);
        }
    }
    if hwnd == 0 {
        return;
    }
    let h = hwnd as HWND;
    let (tw, th) = target_window_size(pane, crate::video::fullscreen::frame_window_size());
    unsafe {
        let mut cur: RECT = std::mem::zeroed();
        let (cur_w, cur_h) = if GetClientRect(h, &mut cur) != 0 {
            (cur.right.saturating_sub(cur.left), cur.bottom.saturating_sub(cur.top))
        } else {
            (0, 0)
        };
        let send_sizemove = notify_resize && cur_w > 0 && cur_h > 0 && (cur_w != tw || cur_h != th);
        let style = GetWindowLongW(h, GWL_STYLE) as u32;
        let want_style = (style & !CHROME_STYLES) | WS_POPUP;
        let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
        let want_ex = (ex | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE) & !WS_EX_APPWINDOW;
        let toggle = IsWindowVisible(h) != 0 && ((ex & WS_EX_TOOLWINDOW) == 0 || (ex & WS_EX_APPWINDOW) != 0);
        if toggle {
            ShowWindowAsync(h, SW_HIDE);
        }
        if want_style != style {
            SetWindowLongW(h, GWL_STYLE, want_style as i32);
        }
        if want_ex != ex {
            SetWindowLongW(h, GWL_EXSTYLE, want_ex as i32);
        }
        // Topmost isn't a style SetWindowLong changes.
        if ex & WS_EX_TOPMOST != 0 {
            SetWindowPos(h, HWND_NOTOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS);
        }
        if toggle {
            ShowWindowAsync(h, SW_SHOWNOACTIVATE);
        }
        // Engines that defer back-buffer resets until a drag finishes ignore plain
        // WM_SIZE and wait for WM_EXITSIZEMOVE; bracket the resize asynchronously
        // (SendNotifyMessageW queues before SWP_ASYNCWINDOWPOS's WM_SIZE, and
        // PostMessageW dispatches after it).
        if send_sizemove {
            SendNotifyMessageW(h, WM_ENTERSIZEMOVE, 0, 0);
        }
        SetWindowPos(
            h,
            std::ptr::null_mut(),
            pane.x,
            pane.y,
            tw,
            th,
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED | SWP_ASYNCWINDOWPOS,
        );
        if send_sizemove {
            PostMessageW(h, WM_EXITSIZEMOVE, 0, 0);
            log!("window: resized game window 0x{hwnd:x} from {cur_w}x{cur_h} to {tw}x{th} (with WM_ENTERSIZEMOVE/WM_EXITSIZEMOVE)");
        }
    }
}

/// Makes a split-screen game process Per-Monitor V2 DPI-aware before it creates its
/// windows (falls back to `SetProcessDPIAware` on older Windows). Without this, a
/// DPI-unaware game on a scaled monitor gets a DPI-virtualized window (`GetClientRect`
/// smaller than the physical pane by the DPI scale) while its graphics device renders at
/// the physical pane size, offsetting both the image in the pane and mouse projection.
/// A game that already declared DPI awareness gets `ERROR_ACCESS_DENIED` (harmless no-op).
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

const WM_KEYDOWN: u32 = 0x0100;
const WM_SYSKEYDOWN: u32 = 0x0104;

/// Pure helper: whether `TranslateMessage` should leave message `msg` alone: a key the
/// session's window forwarded (`session::FORWARDED_KEY`), which came with its character
/// already.
pub fn forwarded_key(msg: u32, lparam: isize) -> bool {
    matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN) && lparam & peerparty_protocol::session::FORWARDED_KEY != 0
}

/// A forwarded key isn't made into a second character; it's "translated" all the same
/// (what `TranslateMessage` says for any key message).
unsafe extern "system" fn detour_translate_message(msg: *const Msg) -> i32 {
    if !msg.is_null() && forwarded_key(unsafe { (*msg).message }, unsafe { (*msg).lparam }) {
        return 1;
    }
    TRANSLATE.get().map_or(0, |h| unsafe { h.call(msg) })
}

const TME_LEAVE: u32 = 0x0002;
const TME_QUERY: u32 = 0x4000_0000;
const TME_CANCEL: u32 = 0x8000_0000;

/// Pure helper: what's left of a `TrackMouseEvent` request in a split-screen copy: no
/// "the mouse left" notice (the real mouse is over the session's window, so Windows
/// would send it at once and the game would think the mouse is outside it). None when
/// nothing is left to ask for.
pub fn track_mouse_flags(flags: u32, focus_spoof: bool) -> Option<u32> {
    if !focus_spoof || flags & (TME_QUERY | TME_CANCEL) != 0 || flags & TME_LEAVE == 0 {
        return Some(flags);
    }
    let rest = flags & !TME_LEAVE;
    // TME_NONCLIENT alone qualifies TME_LEAVE / TME_HOVER: nothing left without them.
    (rest & 0x0001 != 0).then_some(rest)
}

unsafe extern "system" fn detour_track_mouse(t: *mut TrackMouse) -> i32 {
    let Some(h) = TRACK_MOUSE.get() else { return 0 };
    if t.is_null() || unsafe { (*t).size } as usize != std::mem::size_of::<TrackMouse>() {
        return unsafe { h.call(t) };
    }
    let flags = unsafe { (*t).flags };
    match track_mouse_flags(flags, FOCUS_SPOOF.load(Ordering::Relaxed)) {
        Some(f) if f == flags => unsafe { h.call(t) },
        Some(f) => {
            let mut copy = TrackMouse {
                size: std::mem::size_of::<TrackMouse>() as u32,
                flags: f,
                hwnd: unsafe { (*t).hwnd },
                hover_time: unsafe { (*t).hover_time },
            };
            unsafe { h.call(&mut copy) }
        }
        None => 1,
    }
}

/// What mouse and key input a split-screen copy's game window was handed
/// (`DispatchMessageW` / `DispatchMessageA`), for its log (`log_mouse`, with the frame
/// rate): plain mouse messages, pointer messages, "the mouse left", key downs, Raw Input,
/// and the last mouse position given.
static MOUSE_MOVES: AtomicUsize = AtomicUsize::new(0);
static MOUSE_BUTTONS: AtomicUsize = AtomicUsize::new(0);
static POINTER_MSGS: AtomicUsize = AtomicUsize::new(0);
static MOUSE_LEAVES: AtomicUsize = AtomicUsize::new(0);
static KEY_DOWNS: AtomicUsize = AtomicUsize::new(0);
static RAW_MSGS: AtomicUsize = AtomicUsize::new(0);
static LAST_MOVE: AtomicUsize = AtomicUsize::new(usize::MAX);

fn count_dispatched(msg: *const Msg) {
    if FOCUS_SPOOF.load(Ordering::Relaxed) && !msg.is_null() {
        let (m, l) = unsafe { ((*msg).message, (*msg).lparam) };
        match m {
            0x0200 => {
                MOUSE_MOVES.fetch_add(1, Ordering::Relaxed);
                LAST_MOVE.store(l as usize & 0xffff_ffff, Ordering::Relaxed);
            }
            0x0201..=0x020D => {
                MOUSE_BUTTONS.fetch_add(1, Ordering::Relaxed);
            }
            0x0241..=0x0251 => {
                POINTER_MSGS.fetch_add(1, Ordering::Relaxed);
            }
            0x02A3 => {
                MOUSE_LEAVES.fetch_add(1, Ordering::Relaxed);
            }
            0x0100 | 0x0104 => {
                KEY_DOWNS.fetch_add(1, Ordering::Relaxed);
            }
            0x00FF => {
                RAW_MSGS.fetch_add(1, Ordering::Relaxed);
            }
            _ => {}
        }
    }
}

unsafe extern "system" fn detour_dispatch_w(msg: *const Msg) -> isize {
    count_dispatched(msg);
    DISPATCH_W.get().map_or(0, |h| unsafe { h.call(msg) })
}

unsafe extern "system" fn detour_dispatch_a(msg: *const Msg) -> isize {
    count_dispatched(msg);
    DISPATCH_A.get().map_or(0, |h| unsafe { h.call(msg) })
}

const PM_REMOVE: u32 = 0x0001;
const WM_MOUSEMOVE_ID: u32 = 0x0200;

/// When a split-screen game consumes `WM_MOUSEMOVE` directly in `PeekMessage` / `GetMessage`
/// (bypassing `DispatchMessage` / `focus_proc`), acknowledge `CursorChannel` and refresh
/// `lparam` from the live projected cursor so coalescing never stalls.
unsafe fn refresh_dequeued_mouse_move(msg: *mut Msg) {
    if !FOCUS_SPOOF.load(Ordering::Relaxed) || msg.is_null() {
        return;
    }
    let m = unsafe { &mut *msg };
    if m.message == WM_MOUSEMOVE_ID && m.hwnd != 0 {
        m.lparam = crate::input::on_forwarded_mouse_move(m.hwnd, m.lparam);
    }
}

unsafe extern "system" fn detour_peek_message_w(msg: *mut Msg, hwnd: isize, min: u32, max: u32, remove: u32) -> i32 {
    let rc = PEEK_MSG_W.get().map_or(0, |h| unsafe { h.call(msg, hwnd, min, max, remove) });
    if rc != 0 && (remove & PM_REMOVE) != 0 {
        unsafe { refresh_dequeued_mouse_move(msg) };
    }
    rc
}

unsafe extern "system" fn detour_peek_message_a(msg: *mut Msg, hwnd: isize, min: u32, max: u32, remove: u32) -> i32 {
    let rc = PEEK_MSG_A.get().map_or(0, |h| unsafe { h.call(msg, hwnd, min, max, remove) });
    if rc != 0 && (remove & PM_REMOVE) != 0 {
        unsafe { refresh_dequeued_mouse_move(msg) };
    }
    rc
}

unsafe extern "system" fn detour_get_message_w(msg: *mut Msg, hwnd: isize, min: u32, max: u32) -> i32 {
    let rc = GET_MSG_W.get().map_or(-1, |h| unsafe { h.call(msg, hwnd, min, max) });
    if rc > 0 {
        unsafe { refresh_dequeued_mouse_move(msg) };
    }
    rc
}

unsafe extern "system" fn detour_get_message_a(msg: *mut Msg, hwnd: isize, min: u32, max: u32) -> i32 {
    let rc = GET_MSG_A.get().map_or(-1, |h| unsafe { h.call(msg, hwnd, min, max) });
    if rc > 0 {
        unsafe { refresh_dequeued_mouse_move(msg) };
    }
    rc
}

/// Pure helper: whether `pt` lies inside `rect` (Win32 right/bottom exclusive).
fn point_in_rect(pt: POINT, r: RECT) -> bool {
    pt.x >= r.left && pt.x < r.right && pt.y >= r.top && pt.y < r.bottom
}

/// In split screen, the session compositor window sits in front of the game window, so
/// `WindowFromPoint(GetCursorPos())` would return the compositor HWND instead of the game's
/// own window. Games that gate hover/cursor rendering on `WindowFromPoint` then ignore the
/// mouse. Return the game's primary window whenever `pt` lands inside its screen rect.
unsafe extern "system" fn detour_window_from_point(pt: POINT) -> isize {
    if FOCUS_SPOOF.load(Ordering::Relaxed) {
        let game = live_primary();
        if game != 0 {
            let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            if unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect(game as HWND, &mut r) } != 0
                && point_in_rect(pt, r)
            {
                crate::log::throttled("window: WindowFromPoint spoofed", 1, |_| {
                    log!("window: WindowFromPoint({}, {}) spoofed to game window 0x{game:x} (compositor sits in front)", pt.x, pt.y);
                });
                return game;
            }
        }
    }
    WINDOW_FROM_POINT.get().map_or(0, |h| unsafe { h.call(pt) })
}

fn spoof_child_hit(parent: isize, pt: POINT, real: isize) -> isize {
    if real != 0 || !FOCUS_SPOOF.load(Ordering::Relaxed) || parent == 0 {
        return real;
    }
    let game = live_primary();
    if parent == game {
        let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        if unsafe { GetClientRect(parent as HWND, &mut r) } != 0 && point_in_rect(pt, r) {
            return parent;
        }
    }
    real
}

unsafe extern "system" fn detour_child_window_from_point(parent: isize, pt: POINT) -> isize {
    let real = CHILD_WINDOW_FROM_POINT.get().map_or(0, |h| unsafe { h.call(parent, pt) });
    spoof_child_hit(parent, pt, real)
}

unsafe extern "system" fn detour_child_window_from_point_ex(parent: isize, pt: POINT, flags: u32) -> isize {
    let real = CHILD_WINDOW_FROM_POINT_EX.get().map_or(0, |h| unsafe { h.call(parent, pt, flags) });
    spoof_child_hit(parent, pt, real)
}

unsafe extern "system" fn detour_real_child_window_from_point(parent: isize, pt: POINT) -> isize {
    let real = REAL_CHILD_WINDOW_FROM_POINT.get().map_or(0, |h| unsafe { h.call(parent, pt) });
    spoof_child_hit(parent, pt, real)
}

/// `SetCapture` fails silently for background windows when the compositor holds foreground,
/// breaking click-and-hold movement and dragging. Track virtual capture per thread (matching
/// Win32's thread-local capture semantics) while focus-spoofing is active.
unsafe extern "system" fn detour_set_capture(hwnd: isize) -> isize {
    let real = SET_CAPTURE.get().map_or(0, |h| unsafe { h.call(hwnd) });
    if !FOCUS_SPOOF.load(Ordering::Relaxed) || hwnd == 0 {
        return real;
    }
    let prev = VIRTUAL_CAPTURE.with(|c| c.replace(hwnd));
    if real != 0 { real } else { prev }
}

unsafe extern "system" fn detour_get_capture() -> isize {
    let real = GET_CAPTURE.get().map_or(0, |h| unsafe { h.call() });
    if real != 0 || !FOCUS_SPOOF.load(Ordering::Relaxed) {
        return real;
    }
    let h = VIRTUAL_CAPTURE.with(|c| c.get());
    if h != 0 && unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindow(h as HWND) } == 0 {
        VIRTUAL_CAPTURE.with(|c| c.set(0));
        return 0;
    }
    h
}

unsafe extern "system" fn detour_release_capture() -> i32 {
    let real = RELEASE_CAPTURE.get().map_or(0, |h| unsafe { h.call() });
    if !FOCUS_SPOOF.load(Ordering::Relaxed) {
        return real;
    }
    let had = VIRTUAL_CAPTURE.with(|c| c.replace(0)) != 0;
    if real != 0 || had { 1 } else { 0 }
}

/// Into the log: the mouse and key input the game window was handed since the last time,
/// where the last mouse move said the mouse is, and where the game finds the cursor.
pub fn log_mouse() {
    if !FOCUS_SPOOF.load(Ordering::Relaxed) {
        return;
    }
    let take = |a: &AtomicUsize| a.swap(0, Ordering::Relaxed);
    let (moves, buttons, pointer, leaves, keys, raw) = (
        take(&MOUSE_MOVES),
        take(&MOUSE_BUTTONS),
        take(&POINTER_MSGS),
        take(&MOUSE_LEAVES),
        take(&KEY_DOWNS),
        take(&RAW_MSGS),
    );
    let last = LAST_MOVE.load(Ordering::Relaxed);
    let at = if last == usize::MAX { "none".to_string() } else { format!("({}, {})", last as u16 as i16, (last >> 16) as u16 as i16) };
    let mut cursor = POINT_ZERO;
    let got = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut cursor) } != 0;
    let hwnd = PRIMARY_HWND.load(Ordering::Relaxed);
    let mut client = POINT_ZERO;
    let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    if hwnd != 0 {
        unsafe {
            windows_sys::Win32::Graphics::Gdi::ClientToScreen(hwnd as HWND, &mut client);
            GetClientRect(hwnd as HWND, &mut rc);
        }
    }
    log!(
        "window: the game window got {moves} mouse moves (the last at {at}), {buttons} mouse buttons, {pointer} pointer messages, {leaves} mouse-left notices, {keys} key downs, {raw} Raw Input messages; GetCursorPos says {} and its client area is {}x{} at ({}, {})",
        if got { format!("({}, {})", cursor.x, cursor.y) } else { "nothing".into() },
        rc.right,
        rc.bottom,
        client.x,
        client.y
    );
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

const WM_DEVICECHANGE: u32 = 0x0219;
const DBT_DEVNODES_CHANGED: usize = 0x0007;
const DBT_DEVICEARRIVAL: usize = 0x8000;
const DBT_DEVICEREMOVECOMPLETE: usize = 0x8004;
const DBT_DEVTYP_DEVICEINTERFACE: u32 = 5;
// GUID_DEVINTERFACE_HID {4D1E55B2-F16F-11CF-88CB-001111000030}.
const GUID_DEVINTERFACE_HID: [u8; 16] = [0xB2, 0x55, 0x1E, 0x4D, 0x6F, 0xF1, 0xCF, 0x11, 0x88, 0xCB, 0x00, 0x11, 0x11, 0x00, 0x00, 0x30];

/// Fallback HID interface path when the seated controller's real path isn't cached yet:
/// valid `\\?\HID#...#{GUID_DEVINTERFACE_HID}` format so handlers that require a non-empty
/// `dbcc_name` (or inspect its prefix/GUID) accept the notification.
const SYNTHETIC_HID_PATH: &str = r"\\?\HID#VID_045E&PID_028E&IG_00#0&0&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";

/// Builds a 4-byte-aligned `DEV_BROADCAST_DEVICEINTERFACE_W` buffer for `path` (falling
/// back to `SYNTHETIC_HID_PATH` when absent or empty). Returns `(buffer, used_real_path)`.
fn build_dev_broadcast_w(path: Option<&[u16]>) -> (Box<[u32]>, bool) {
    let real = path.and_then(|raw| {
        let trimmed = match raw.iter().position(|&c| c == 0) {
            Some(n) => &raw[..n],
            None => raw,
        };
        (!trimmed.is_empty()).then_some(trimmed)
    });
    let synth: Vec<u16>;
    let (units, is_real) = match real {
        Some(u) => (u, true),
        None => {
            synth = SYNTHETIC_HID_PATH.encode_utf16().collect();
            (synth.as_slice(), false)
        }
    };
    let name_bytes = (units.len() + 1) * 2;
    let total_bytes = (28 + name_bytes + 3) & !3;
    let mut bytes = vec![0u8; total_bytes];
    bytes[0..4].copy_from_slice(&(total_bytes as u32).to_le_bytes());
    bytes[4..8].copy_from_slice(&DBT_DEVTYP_DEVICEINTERFACE.to_le_bytes());
    bytes[12..28].copy_from_slice(&GUID_DEVINTERFACE_HID);
    for (i, &ch) in units.iter().enumerate() {
        let off = 28 + i * 2;
        bytes[off..off + 2].copy_from_slice(&ch.to_le_bytes());
    }
    let words = bytes
        .chunks_exact(4)
        .map(|c| u32::from_ne_bytes([c[0], c[1], c[2], c[3]]))
        .collect::<Vec<u32>>()
        .into_boxed_slice();
    (words, is_real)
}

/// Timeout per `SendMessageTimeoutW` delivery of a pointer-carrying `WM_DEVICECHANGE`.
const DEVICE_CHANGE_TIMEOUT_MS: u32 = 200;

const WM_INPUT_DEVICE_CHANGE: u32 = 0x00FE;
const GIDC_ARRIVAL: usize = 1;
const GIDC_REMOVAL: usize = 2;
const RIDEV_REMOVE_FLAG: u32 = 0x0000_0001;
const RIDEV_PAGEONLY_FLAG: u32 = 0x0000_0020;
const RIDEV_DEVNOTIFY_FLAG: u32 = 0x0000_2000;

/// HWNDs that registered `RIDEV_DEVNOTIFY` for HID gamepads/joysticks via
/// `RegisterRawInputDevices`, so `notify_devices_changed` can also synthesize
/// `WM_INPUT_DEVICE_CHANGE` (`GIDC_ARRIVAL` / `GIDC_REMOVAL`).
static RAW_DEVNOTIFY_HWNDS: Mutex<Vec<usize>> = Mutex::new(Vec::new());

fn is_controller_raw_devnotify(d: &RawInputDevice) -> bool {
    if d.flags & RIDEV_DEVNOTIFY_FLAG == 0 {
        return false;
    }
    (d.usage_page == 1 && (matches!(d.usage, 4 | 5 | 8) || (d.usage == 0 && d.flags & RIDEV_PAGEONLY_FLAG != 0)))
        || d.usage_page == 2
}

fn record_raw_devnotify(slice: &[RawInputDevice], fallback: isize) {
    let mut hwnds = RAW_DEVNOTIFY_HWNDS.lock().unwrap_or_else(|e| e.into_inner());
    for d in slice {
        let target = if d.hwnd_target != 0 { d.hwnd_target as usize } else { fallback as usize };
        if target == 0 {
            continue;
        }
        let controller_usage = (d.usage_page == 1 && matches!(d.usage, 0 | 4 | 5 | 8)) || d.usage_page == 2;
        if d.flags & RIDEV_REMOVE_FLAG != 0 && controller_usage {
            hwnds.retain(|&h| h != target);
        } else if is_controller_raw_devnotify(d) && !hwnds.contains(&target) {
            if hwnds.len() >= 32 {
                hwnds.remove(0);
            }
            hwnds.push(target);
        }
    }
}

struct DeviceNotifyJob {
    hwnds: Vec<usize>,
    message_only: usize,
    arrival: Option<(Box<[u32]>, bool)>,
    removal: Option<(Box<[u32]>, bool)>,
    raw_notify_hwnds: Vec<usize>,
    arrival_raw_handle: Option<isize>,
    removal_raw_handle: Option<isize>,
}

/// Sends `WM_DEVICECHANGE` synchronously via `SendMessageTimeoutW` for pointer-carrying
/// `DBT_DEVICEARRIVAL` / `DBT_DEVICEREMOVECOMPLETE` events: Windows rejects `PostMessage`,
/// `SendNotifyMessage`, and `SendMessageCallback` for `wParam & 0x8000 != 0` with
/// `ERROR_MESSAGE_SYNC_ONLY` (1159), while `SendMessageTimeoutW` delivers `_W` to Unicode
/// windows and converts to `_A` for ANSI windows automatically.
fn deliver_device_change(job: &DeviceNotifyJob) -> (usize, usize, u32) {
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, SMTO_ABORTIFHUNG, SMTO_NORMAL, SendMessageTimeoutW};
    let mut delivered = 0usize;
    let mut failed = 0usize;
    let mut last_err = 0u32;
    for &h in &job.hwnds {
        let hwnd = h as HWND;
        let mut ok = unsafe { PostMessageW(hwnd, WM_DEVICECHANGE, DBT_DEVNODES_CHANGED, 0) } != 0;
        let send_iface = |w: usize, buf: &[u32]| -> Result<(), u32> {
            let mut result = 0usize;
            if unsafe {
                SendMessageTimeoutW(
                    hwnd,
                    WM_DEVICECHANGE,
                    w,
                    buf.as_ptr() as isize,
                    SMTO_ABORTIFHUNG | SMTO_NORMAL,
                    DEVICE_CHANGE_TIMEOUT_MS,
                    &mut result,
                )
            } != 0
            {
                Ok(())
            } else {
                Err(unsafe { GetLastError() })
            }
        };
        let mut iface_ok = false;
        let mut iface_err = None;
        if let Some((buf, _)) = &job.removal {
            match send_iface(DBT_DEVICEREMOVECOMPLETE, buf) {
                Ok(()) => iface_ok = true,
                Err(e) => iface_err = Some(e),
            }
        }
        if let Some((buf, _)) = &job.arrival {
            match send_iface(DBT_DEVICEARRIVAL, buf) {
                Ok(()) => iface_ok = true,
                Err(e) => iface_err = Some(e),
            }
        }
        ok |= iface_ok;
        if iface_ok {
            delivered += 1;
        } else if let Some(e) = iface_err {
            failed += 1;
            last_err = e;
        } else if ok {
            delivered += 1;
        }
    }
    for &h in &job.raw_notify_hwnds {
        let hwnd = h as HWND;
        if let Some(dev) = job.removal_raw_handle
            && dev != 0
        {
            let _ = unsafe { PostMessageW(hwnd, WM_INPUT_DEVICE_CHANGE, GIDC_REMOVAL, dev) };
        }
        if let Some(dev) = job.arrival_raw_handle
            && dev != 0
        {
            let _ = unsafe { PostMessageW(hwnd, WM_INPUT_DEVICE_CHANGE, GIDC_ARRIVAL, dev) };
        }
    }
    (delivered, failed, last_err)
}

fn device_notify_sender() -> Option<&'static Mutex<std::sync::mpsc::Sender<DeviceNotifyJob>>> {
    static TX: OnceLock<Option<Mutex<std::sync::mpsc::Sender<DeviceNotifyJob>>>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<DeviceNotifyJob>();
        std::thread::Builder::new()
            .name("peerparty-devchg".into())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    let what = match (job.removal.is_some(), job.arrival.is_some()) {
                        (true, true) => "devices changed, a HID device removed and one arrived",
                        (false, true) => "devices changed and a HID device arrived",
                        (true, false) => "devices changed and a HID device removed",
                        (false, false) => "devices changed",
                    };
                    let path_kind = if job.arrival.as_ref().is_some_and(|(_, r)| *r) || job.removal.as_ref().is_some_and(|(_, r)| *r) {
                        "real HID path"
                    } else {
                        "synthetic HID path"
                    };
                    let (delivered, failed, last_err) = deliver_device_change(&job);
                    let list: Vec<String> = job.hwnds.iter().map(|h| format!("0x{h:x}")).collect();
                    let note = if failed > 0 {
                        format!(", {failed} timed out/failed (last err={last_err})")
                    } else {
                        String::new()
                    };
                    log!(
                        "window: told {delivered}/{} game window(s) [{}] that controllers changed (WM_DEVICECHANGE, {what}, {path_kind}; {} message-only{note})",
                        job.hwnds.len(),
                        list.join(", "),
                        job.message_only
                    );
                }
            })
            .ok()?;
        Some(Mutex::new(tx))
    })
    .as_ref()
}

/// Tells this process's windows that its controllers changed (`WM_DEVICECHANGE`), posting
/// `DBT_DEVNODES_CHANGED` and synchronously sending `DBT_DEVICEARRIVAL` /
/// `DBT_DEVICEREMOVECOMPLETE` with a non-empty `DEV_BROADCAST_DEVICEINTERFACE_W` on a
/// worker thread so the IPC loop never blocks.
pub fn notify_devices_changed(change: &crate::input::DeviceChange) {
    struct Collect {
        pid: u32,
        hwnds: Vec<usize>,
    }
    unsafe extern "system" fn each(h: HWND, l: isize) -> i32 {
        let c = unsafe { &mut *(l as *mut Collect) };
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(h, &mut pid) };
        if pid == c.pid {
            c.hwnds.push(h as usize);
        }
        1
    }
    let mut c = Collect { pid: unsafe { GetCurrentProcessId() }, hwnds: Vec::new() };
    unsafe { EnumWindows(Some(each), &mut c as *mut Collect as isize) };
    // Message-only windows (SDL's and Unity's device watchers) aren't top-level ones:
    // EnumWindows doesn't list them.
    let mut msg_only = Vec::new();
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowExW, HWND_MESSAGE};
        let mut after: HWND = std::ptr::null_mut();
        for _ in 0..4096 {
            let h = unsafe { FindWindowExW(HWND_MESSAGE, after, std::ptr::null(), std::ptr::null()) };
            if h.is_null() {
                break;
            }
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(h, &mut pid) };
            if pid == c.pid && !c.hwnds.contains(&(h as usize)) && !msg_only.contains(&(h as usize)) {
                msg_only.push(h as usize);
            }
            after = h;
        }
    }
    let message_only = msg_only.len();
    // Order: primary game window first, then message-only device watchers, then other
    // top-level windows so an unpumped helper/IME window never delays the game window.
    let primary = PRIMARY_HWND.load(Ordering::Relaxed);
    let mut hwnds = Vec::with_capacity(c.hwnds.len() + msg_only.len() + 1);
    if primary != 0 {
        hwnds.push(primary);
    }
    for h in msg_only {
        if !hwnds.contains(&h) {
            hwnds.push(h);
        }
    }
    for h in c.hwnds {
        if !hwnds.contains(&h) {
            hwnds.push(h);
        }
    }
    let raw_notify_hwnds = RAW_DEVNOTIFY_HWNDS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let job = DeviceNotifyJob {
        hwnds,
        message_only,
        arrival: change.arrived.then(|| build_dev_broadcast_w(change.arrival_path.as_deref())),
        removal: change.removed.then(|| build_dev_broadcast_w(change.removal_path.as_deref())),
        raw_notify_hwnds,
        arrival_raw_handle: change.arrived.then_some(change.arrival_raw_handle).flatten(),
        removal_raw_handle: change.removed.then_some(change.removal_raw_handle).flatten(),
    };
    if let Some(tx) = device_notify_sender() {
        let _ = tx.lock().unwrap_or_else(|e| e.into_inner()).send(job);
    } else {
        let _ = deliver_device_change(&job);
    }
}

/// Pure helper: whether a `CreateWindowExW` call looks like the game's top-level window
/// in a split-screen session (never a child, message-only, existing tool, or tiny helper
/// window).
pub fn should_contain_created_window(ex_style: u32, style: u32, w: i32, h: i32, parent: isize) -> bool {
    if parent != 0 {
        return false;
    }
    if style & WS_CHILD != 0 || ex_style & WS_EX_TOOLWINDOW != 0 {
        return false;
    }
    const CW_USEDEFAULT: i32 = i32::MIN;
    if w == CW_USEDEFAULT || h == CW_USEDEFAULT {
        return (style & (WS_CAPTION | WS_OVERLAPPEDWINDOW | WS_POPUP)) != 0;
    }
    w >= 320 && h >= 200
}

/// Pure helper: maps `GetSystemMetrics(index)` to the spoofed viewport when applicable.
pub fn spoof_system_metric(index: i32, real: i32, vp: Option<(u32, u32)>) -> i32 {
    let Some((w, h)) = vp else { return real };
    match index {
        SM_CXSCREEN | SM_CXFULLSCREEN | SM_CXVIRTUALSCREEN => clamp_i32(w),
        SM_CYSCREEN | SM_CYFULLSCREEN | SM_CYVIRTUALSCREEN => clamp_i32(h),
        _ => real,
    }
}

/// Pure helper: whether a window message represents focus loss that should be suppressed
/// while `focus_spoof` is enabled.
pub fn should_suppress_focus_loss(msg: u32, wparam: usize, focus_spoof: bool) -> bool {
    if !focus_spoof {
        return false;
    }
    match msg {
        WM_KILLFOCUS => true,
        WM_ACTIVATE => (wparam & 0xFFFF) == 0,
        WM_ACTIVATEAPP => wparam == 0,
        // The frame drawn inactive, which some engines take as the focus gone too.
        WM_NCACTIVATE => wparam == 0,
        _ => false,
    }
}

/// Pure helper: chooses the returned HWND for `GetForegroundWindow` / `GetActiveWindow` /
/// `GetFocus`. When `focus_spoof` is active and `real` is null or belongs to another
/// process (`real_is_ours == false`), returns `primary` if known.
pub fn spoof_focus_hwnd(real: isize, real_is_ours: bool, primary: isize, focus_spoof: bool) -> isize {
    if focus_spoof && !real_is_ours && primary != 0 {
        primary
    } else {
        real
    }
}

fn is_our_window(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd as _, &mut pid) };
    pid != 0 && pid == unsafe { GetCurrentProcessId() }
}

fn patch_monitor_info(mon: isize, mi: *mut MonitorInfo) {
    if mi.is_null() {
        return;
    }
    let Some((w, h)) = screen_for_caller() else { return };
    let mi = unsafe { &mut *mi };
    if (mi.cb_size as usize) < std::mem::size_of::<MonitorInfo>() {
        return;
    }
    let r = RECT { left: 0, top: 0, right: clamp_i32(w), bottom: clamp_i32(h) };
    mi.rc_monitor = r;
    mi.rc_work = r;
    // In a pane, EnumDisplayMonitors lists only the pane's monitor: mark it primary so
    // callers expecting MONITORINFOF_PRIMARY among enumerated monitors still find one
    // when the pane sits on a secondary monitor.
    const MONITORINFOF_PRIMARY: u32 = 1;
    if pane_monitor() == Some(mon) {
        mi.dw_flags |= MONITORINFOF_PRIMARY;
    }
}

/// Offset of `dmPosition` (`POINTL`: `x: i32`, `y: i32`) in `DEVMODEW` (76) and `DEVMODEA` (44).
const DEVMODEW_POSITION: usize = 76;
const DEVMODEA_POSITION: usize = 44;

fn patch_devmode(mode: u32, dm: *mut u8, off_size: usize, off_w: usize, off_h: usize) {
    if dm.is_null() || (mode != ENUM_CURRENT_SETTINGS && mode != ENUM_REGISTRY_SETTINGS && mode != 0) {
        return;
    }
    let dm_size = unsafe { (dm.add(off_size) as *const u16).read_unaligned() } as usize;
    let needed = off_w.max(off_h) + std::mem::size_of::<u32>();
    if dm_size < needed {
        return;
    }
    let Some((w, h)) = screen_for_caller() else { return };
    unsafe {
        (dm.add(off_w) as *mut u32).write_unaligned(w);
        (dm.add(off_h) as *mut u32).write_unaligned(h);
        // Zero `dmPosition` on ENUM_CURRENT_SETTINGS so copies on secondary monitors (e.g.
        // x = 1920) see virtual origin (0, 0) matching GetMonitorInfo's rcMonitor.
        if mode == ENUM_CURRENT_SETTINGS {
            let off_pos = if off_size == DEVMODEW_SIZE { DEVMODEW_POSITION } else { DEVMODEA_POSITION };
            if dm_size >= off_pos + 8 {
                (dm.add(off_pos) as *mut i32).write_unaligned(0);
                (dm.add(off_pos + 4) as *mut i32).write_unaligned(0);
            }
        }
    }
}

unsafe extern "system" fn detour_change_display_ex_w(device: usize, mode: usize, hwnd: isize, flags: u32, param: usize) -> i32 {
    keep_display_mode(mode).unwrap_or_else(|| CHANGE_DISPLAY_EX_W.get().map_or(-1, |h| unsafe { h.call(device, mode, hwnd, flags, param) }))
}

unsafe extern "system" fn detour_change_display_ex_a(device: usize, mode: usize, hwnd: isize, flags: u32, param: usize) -> i32 {
    keep_display_mode(mode).unwrap_or_else(|| CHANGE_DISPLAY_EX_A.get().map_or(-1, |h| unsafe { h.call(device, mode, hwnd, flags, param) }))
}

unsafe extern "system" fn detour_change_display_w(mode: usize, flags: u32) -> i32 {
    keep_display_mode(mode).unwrap_or_else(|| CHANGE_DISPLAY_W.get().map_or(-1, |h| unsafe { h.call(mode, flags) }))
}

unsafe extern "system" fn detour_change_display_a(mode: usize, flags: u32) -> i32 {
    keep_display_mode(mode).unwrap_or_else(|| CHANGE_DISPLAY_A.get().map_or(-1, |h| unsafe { h.call(mode, flags) }))
}

unsafe extern "system" fn detour_get_system_metrics(index: i32) -> i32 {
    let real = match GET_METRICS.get() {
        Some(h) => unsafe { h.call(index) },
        None => 0,
    };
    if !spoofed_metric(index) {
        return real;
    }
    spoof_system_metric(index, real, screen_for_caller())
}

/// Whether `spoof_system_metric` changes metric `index`: the rest skip the session's
/// lock (a game asks for metrics often, most of them not these).
fn spoofed_metric(index: i32) -> bool {
    matches!(index, SM_CXSCREEN | SM_CXFULLSCREEN | SM_CXVIRTUALSCREEN | SM_CYSCREEN | SM_CYFULLSCREEN | SM_CYVIRTUALSCREEN)
}

unsafe extern "system" fn detour_get_monitor_info_w(mon: isize, mi: *mut MonitorInfo) -> i32 {
    let Some(h) = MONITOR_INFO_W.get() else { return 0 };
    let ok = unsafe { h.call(mon, mi) };
    if ok != 0 {
        patch_monitor_info(mon, mi);
    }
    ok
}

unsafe extern "system" fn detour_get_monitor_info_a(mon: isize, mi: *mut MonitorInfo) -> i32 {
    let Some(h) = MONITOR_INFO_A.get() else { return 0 };
    let ok = unsafe { h.call(mon, mi) };
    if ok != 0 {
        patch_monitor_info(mon, mi);
    }
    ok
}

/// `DEVMODEW` and `DEVMODEA`'s sizes, without driver data.
const DEVMODEW_FULL: u16 = 220;
const DEVMODEA_FULL: u16 = 156;

/// The real numbered modes kept for `pane_mode`, per display (and A or W): the
/// monitor's modes at its current resolution and colour depth, by their real numbers.
static MODE_LISTS: Mutex<Vec<(String, Vec<u32>)>> = Mutex::new(Vec::new());
/// Monitor handle `MODE_LISTS` was built for; invalidated whenever a copy moves across monitors.
static MODE_LISTS_MONITOR: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// `EnumDisplaySettings*`'s numbered modes (`mode` 0, 1, ...) in a pane (`modes`): the
/// pane's size at each refresh rate the monitor has at its current resolution, and no
/// other size, as DXGI's and Direct3D 9's lists are. A game that checks its saved
/// resolution against the list (or picks the largest) finds the pane's. `call(i, buf)`
/// is the real call for mode `i`; `key` names the display. None: not answered here.
fn pane_mode(key: String, wide: bool, mode: u32, dm: *mut u8, call: impl Fn(u32, *mut u8) -> i32) -> Option<i32> {
    if dm.is_null() || mode == ENUM_CURRENT_SETTINGS || mode == ENUM_REGISTRY_SETTINGS {
        return None;
    }
    let cur_mon = pane_monitor().unwrap_or(0);
    if MODE_LISTS_MONITOR.swap(cur_mon, Ordering::AcqRel) != cur_mon {
        if let Ok(mut lists) = MODE_LISTS.lock() {
            lists.clear();
        }
    }
    let (w, h) = modes_for_caller()?;
    let (off_size, off_w, off_h, full) = if wide {
        (DEVMODEW_SIZE, DEVMODEW_PELS_WIDTH, DEVMODEW_PELS_HEIGHT, DEVMODEW_FULL)
    } else {
        (DEVMODEA_SIZE, DEVMODEA_PELS_WIDTH, DEVMODEA_PELS_HEIGHT, DEVMODEA_FULL)
    };
    let dm_size = unsafe { (dm.add(off_size) as *const u16).read_unaligned() } as usize;
    if dm_size < off_h + 4 {
        return None;
    }
    let key = format!("{}{key}", if wide { "w:" } else { "a:" });
    let cached = crate::sys::lock(&MODE_LISTS).iter().find(|(k, _)| *k == key).map(|(_, l)| l.clone());
    let list = match cached {
        Some(l) => l,
        None => {
            let mut buf = [0u8; 512];
            let fresh = |buf: &mut [u8; 512]| {
                buf.fill(0);
                buf[off_size..off_size + 2].copy_from_slice(&full.to_le_bytes());
            };
            let read = |buf: &[u8; 512], off: usize| u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]]);
            fresh(&mut buf);
            if call(ENUM_CURRENT_SETTINGS, buf.as_mut_ptr()) == 0 {
                return None;
            }
            // dmBitsPerPel is just before dmPelsWidth.
            let cur = (read(&buf, off_w), read(&buf, off_h), read(&buf, off_w - 4));
            let mut l = Vec::new();
            for i in 0..4096u32 {
                fresh(&mut buf);
                if call(i, buf.as_mut_ptr()) == 0 {
                    break;
                }
                if (read(&buf, off_w), read(&buf, off_h), read(&buf, off_w - 4)) == cur {
                    l.push(i);
                }
            }
            crate::sys::lock(&MODE_LISTS).push((key, l.clone()));
            l
        }
    };
    if list.is_empty() {
        return None;
    }
    let Some(&real) = list.get(mode as usize) else { return Some(0) };
    let ok = call(real, dm);
    if ok != 0 {
        unsafe {
            (dm.add(off_w) as *mut u32).write_unaligned(w);
            (dm.add(off_h) as *mut u32).write_unaligned(h);
        }
        static TOLD: AtomicBool = AtomicBool::new(false);
        if !TOLD.swap(true, Ordering::Relaxed) {
            log!("window: the game lists the display's modes (EnumDisplaySettings): each reads as its pane's {w}x{h}, at the monitor's {} refresh rate(s)", list.len());
        }
    }
    Some(ok)
}

fn display_key_w(dev: *const u16) -> String {
    if dev.is_null() {
        return String::new();
    }
    let mut n = 0;
    while n < 64 && unsafe { *dev.add(n) } != 0 {
        n += 1;
    }
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(dev, n) }).to_ascii_lowercase()
}

fn display_key_a(dev: *const u8) -> String {
    if dev.is_null() {
        return String::new();
    }
    let mut n = 0;
    while n < 64 && unsafe { *dev.add(n) } != 0 {
        n += 1;
    }
    String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(dev, n) }).to_ascii_lowercase()
}

unsafe extern "system" fn detour_enum_display_w(dev: *const u16, mode: u32, dm: *mut u8) -> i32 {
    let Some(h) = ENUM_DISP_W.get() else { return 0 };
    if let Some(r) = pane_mode(display_key_w(dev), true, mode, dm, |i, b| unsafe { h.call(dev, i, b) }) {
        return r;
    }
    let ok = unsafe { h.call(dev, mode, dm) };
    if ok != 0 {
        patch_devmode(mode, dm, DEVMODEW_SIZE, DEVMODEW_PELS_WIDTH, DEVMODEW_PELS_HEIGHT);
    }
    ok
}

unsafe extern "system" fn detour_enum_display_a(dev: *const u8, mode: u32, dm: *mut u8) -> i32 {
    let Some(h) = ENUM_DISP_A.get() else { return 0 };
    if let Some(r) = pane_mode(display_key_a(dev), false, mode, dm, |i, b| unsafe { h.call(dev, i, b) }) {
        return r;
    }
    let ok = unsafe { h.call(dev, mode, dm) };
    if ok != 0 {
        patch_devmode(mode, dm, DEVMODEA_SIZE, DEVMODEA_PELS_WIDTH, DEVMODEA_PELS_HEIGHT);
    }
    ok
}

/// Whether the window really in front (not as the game is told) is one of this
/// process's.
fn real_foreground_is_ours() -> bool {
    let real = match GET_FOREGROUND.get() {
        Some(h) => unsafe { h.call() },
        None => unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() as isize },
    };
    is_our_window(real)
}

/// Pure helper: whether `SetForegroundWindow` on a game window should return true
/// without touching real Windows foreground (split-screen pane containment with focus
/// spoofing on: calling the real API either fails under Windows' foreground lock while
/// the session compositor is in front, causing engines to fall back to windowed mode, or
/// steals real foreground from the session).
pub fn spoof_foreground_call(is_contained: bool, focus_spoof: bool) -> bool {
    is_contained && focus_spoof
}

unsafe extern "system" fn detour_get_foreground() -> isize {
    let real = GET_FOREGROUND.get().map_or(0, |h| unsafe { h.call() });
    let spoof = FOCUS_SPOOF.load(Ordering::Relaxed);
    // The game's own window (the usual answer) is ours: no lookups.
    if !spoof || (real != 0 && real as usize == PRIMARY_HWND.load(Ordering::Relaxed)) {
        return real;
    }
    spoof_focus_hwnd(real, is_our_window(real), live_primary(), true)
}

unsafe extern "system" fn detour_set_foreground_window(h: isize) -> i32 {
    maybe_promote_contained(h);
    if spoof_foreground_call(contained(h).is_some(), FOCUS_SPOOF.load(Ordering::Relaxed)) {
        crate::log::throttled("window: set foreground spoof", 3, |_| {
            log!("window: the game called SetForegroundWindow(0x{h:x}) on its pane window: answered true without stealing the session's foreground");
        });
        return 1;
    }
    SET_FOREGROUND.get().map_or(0, |f| unsafe { f.call(h) })
}

unsafe extern "system" fn detour_bring_window_to_top(h: isize) -> i32 {
    maybe_promote_contained(h);
    if contained(h).is_some() {
        crate::log::throttled("window: bring to top", 3, |_| {
            log!("window: the game called BringWindowToTop(0x{h:x}) on its pane window: kept behind the session's window");
        });
        return 1;
    }
    BRING_TO_TOP.get().map_or(0, |f| unsafe { f.call(h) })
}

unsafe extern "system" fn detour_get_active() -> isize {
    let real = GET_ACTIVE.get().map_or(0, |h| unsafe { h.call() });
    let spoof = FOCUS_SPOOF.load(Ordering::Relaxed);
    // The game's own window (the usual answer) is ours: no lookups.
    if !spoof || (real != 0 && real as usize == PRIMARY_HWND.load(Ordering::Relaxed)) {
        return real;
    }
    spoof_focus_hwnd(real, is_our_window(real), live_primary(), true)
}

unsafe extern "system" fn detour_get_focus() -> isize {
    let real = GET_FOCUS.get().map_or(0, |h| unsafe { h.call() });
    let spoof = FOCUS_SPOOF.load(Ordering::Relaxed);
    // The game's own window (the usual answer) is ours: no lookups.
    if !spoof || (real != 0 && real as usize == PRIMARY_HWND.load(Ordering::Relaxed)) {
        return real;
    }
    spoof_focus_hwnd(real, is_our_window(real), live_primary(), true)
}

unsafe extern "system" fn detour_register_raw_input(
    devices: *const RawInputDevice,
    count: u32,
    cb_size: u32,
) -> i32 {
    let Some(hook) = REGISTER_RAW_INPUT.get() else { return 0 };
    if !wants_hooks()
        || sinks_skipped()
        || devices.is_null()
        || count == 0
        || count > 64
        || cb_size as usize != std::mem::size_of::<RawInputDevice>()
    {
        return unsafe { hook.call(devices, count, cb_size) };
    }
    let slice = unsafe { std::slice::from_raw_parts(devices, count as usize) };
    let mut patched: Vec<RawInputDevice> = slice.to_vec();
    let fallback = PRIMARY_HWND.load(Ordering::Relaxed) as isize;
    let mut upgraded = 0usize;
    for d in &mut patched {
        if upgrade_raw_input_device(d, fallback) {
            upgraded += 1;
        }
    }
    if upgraded > 0 {
        let rc = unsafe { hook.call(patched.as_ptr(), patched.len() as u32, cb_size) };
        if rc != 0 {
            record_raw_devnotify(&patched, fallback);
            RAW_SINKS_UPGRADED.store(true, Ordering::Relaxed);
            crate::log::throttled("window: register raw input", 4, |_| {
                let summary: Vec<String> = patched
                    .iter()
                    .map(|d| format!("{}:{} flags={:#x} hwnd=0x{:x}", d.usage_page, d.usage, d.flags, d.hwnd_target as usize))
                    .collect();
                log!("window: RegisterRawInputDevices upgraded {upgraded} of {count} device(s) to RIDEV_INPUTSINK [{}]", summary.join(", "));
            });
            return rc;
        }
    }
    let rc = unsafe { hook.call(devices, count, cb_size) };
    if rc != 0 {
        record_raw_devnotify(slice, fallback);
        crate::log::throttled("window: register raw input passthrough", 4, |_| {
            let summary: Vec<String> = slice
                .iter()
                .map(|d| format!("{}:{} flags={:#x} hwnd=0x{:x}", d.usage_page, d.usage, d.flags, d.hwnd_target as usize))
                .collect();
            log!("window: RegisterRawInputDevices passed through {count} device(s) [{}]", summary.join(", "));
        });
    }
    rc
}

/// Win32 integer atom for the standard dialog box class (`WC_DIALOG` / `"#32770"`).
const DIALOG_CLASS_ATOM: usize = 32770;

/// Whether a `CreateWindowExW` `lpClassName` names the standard Win32 dialog class
/// (`MAKEINTATOM(32770)` or `"#32770"`). Values below `0x10000` are atoms, never pointers.
fn is_dialog_class_w(class_name: *const u16) -> bool {
    let addr = class_name as usize;
    if addr == 0 {
        return false;
    }
    if addr < 0x10000 {
        return addr == DIALOG_CLASS_ATOM;
    }
    const WANT: [u16; 7] = [b'#' as u16, b'3' as u16, b'2' as u16, b'7' as u16, b'7' as u16, b'0' as u16, 0];
    for (i, &w) in WANT.iter().enumerate() {
        if unsafe { *class_name.add(i) } != w {
            return false;
        }
    }
    true
}

/// ANSI form of `is_dialog_class_w`.
fn is_dialog_class_a(class_name: *const u8) -> bool {
    let addr = class_name as usize;
    if addr == 0 {
        return false;
    }
    if addr < 0x10000 {
        return addr == DIALOG_CLASS_ATOM;
    }
    const WANT: [u8; 7] = *b"#32770\0";
    for (i, &w) in WANT.iter().enumerate() {
        if unsafe { *class_name.add(i) } != w {
            return false;
        }
    }
    true
}

/// Pure helper: whether `CreateWindowEx` should strip `WS_VISIBLE` so a newly created
/// top-level window does not surface at `HWND_TOP` above the fullscreen compositor before
/// being shown atomically behind it.
pub fn should_defer_create_visible(is_contained_create: bool, style: u32, has_live_compositor: bool) -> bool {
    is_contained_create && (style & WS_VISIBLE) != 0 && (style & WS_CHILD) == 0 && has_live_compositor
}

/// Pure helper: whether a non-contained, non-dialog, non-child top-level helper/splash
/// window should be sunk behind the fullscreen compositor while split-screen containment
/// is active.
pub fn should_sink_helper_window(is_contained: bool, is_dialog: bool, style: u32, containment_active: bool, has_live_compositor: bool) -> bool {
    !is_contained && !is_dialog && (style & WS_CHILD) == 0 && containment_active && has_live_compositor
}

/// Restores visibility for a top-level window whose `WS_VISIBLE` was stripped during
/// `CreateWindowEx`, showing it atomically behind the compositor and falling back to
/// `ShowWindow` only if the compositor vanished.
fn show_deferred_created_window(hwnd: isize) {
    if show_behind_compositor(hwnd) {
        return;
    }
    if let Some(show) = SHOW_WINDOW.get() {
        unsafe { show.call(hwnd, SW_SHOWNOACTIVATE) };
    } else {
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::ShowWindow(hwnd as HWND, SW_SHOWNOACTIVATE) };
    }
}

unsafe extern "system" fn detour_create_window_ex_w(
    mut ex_style: u32,
    class_name: *const u16,
    window_name: *const u16,
    mut style: u32,
    mut x: i32,
    mut y: i32,
    mut w: i32,
    mut h: i32,
    parent: isize,
    menu: isize,
    instance: isize,
    param: *const core::ffi::c_void,
) -> isize {
    let Some(hook) = CREATE_WINDOW_EX_W.get() else { return 0 };
    let is_dlg = is_dialog_class_w(class_name);
    let is_contained = !is_dlg && contain_created(&mut ex_style, &mut style, &mut x, &mut y, &mut w, &mut h, parent);
    let asked = (x, y);
    if !is_contained {
        place_other_created(style, is_dlg, &mut x, &mut y, w, h, parent);
    }
    const HWND_MESSAGE: isize = -3;
    let has_comp = live_compositor_hwnd() != 0;
    let defer_visible = should_defer_create_visible(is_contained, style, has_comp)
        || ((style & WS_VISIBLE) != 0
            && parent != HWND_MESSAGE
            && should_sink_helper_window(is_contained, is_dlg, style, current_pane().is_some(), has_comp));
    if defer_visible {
        style &= !WS_VISIBLE;
    }
    let hwnd = unsafe { hook.call(ex_style, class_name, window_name, style, x, y, w, h, parent, menu, instance, param) };
    if is_contained && hwnd != 0 {
        note_created_window(hwnd as usize, defer_visible);
    } else if hwnd != 0 {
        if asked != (x, y) {
            told_other_placed(hwnd, asked, (x, y), is_dlg);
        } else if is_dlg {
            place_other_window_now(hwnd);
        }
    }
    if defer_visible && hwnd != 0 {
        show_deferred_created_window(hwnd);
    }
    hwnd
}

/// A window the game is making goes straight into its pane, as `reposition_window`
/// puts one already there (the pane's size: the window is the pane). Whether it did.
fn contain_created(ex_style: &mut u32, style: &mut u32, x: &mut i32, y: &mut i32, w: &mut i32, h: &mut i32, parent: isize) -> bool {
    let Some(pane) = current_pane() else { return false };
    if !should_contain_created_window(*ex_style, *style, *w, *h, parent) {
        return false;
    }
    *style = (*style & !CHROME_STYLES) | WS_POPUP;
    *ex_style = (*ex_style | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE) & !(WS_EX_APPWINDOW | WS_EX_TOPMOST);
    (*x, *y, *w, *h) = (pane.x, pane.y, clamp_i32(pane.width), clamp_i32(pane.height));
    true
}

/// The ANSI form, for games built without Unicode.
unsafe extern "system" fn detour_create_window_ex_a(
    mut ex_style: u32,
    class_name: *const u8,
    window_name: *const u8,
    mut style: u32,
    mut x: i32,
    mut y: i32,
    mut w: i32,
    mut h: i32,
    parent: isize,
    menu: isize,
    instance: isize,
    param: *const core::ffi::c_void,
) -> isize {
    let Some(hook) = CREATE_WINDOW_EX_A.get() else { return 0 };
    let is_dlg = is_dialog_class_a(class_name);
    let is_contained = !is_dlg && contain_created(&mut ex_style, &mut style, &mut x, &mut y, &mut w, &mut h, parent);
    let asked = (x, y);
    if !is_contained {
        place_other_created(style, is_dlg, &mut x, &mut y, w, h, parent);
    }
    const HWND_MESSAGE: isize = -3;
    let has_comp = live_compositor_hwnd() != 0;
    let defer_visible = should_defer_create_visible(is_contained, style, has_comp)
        || ((style & WS_VISIBLE) != 0
            && parent != HWND_MESSAGE
            && should_sink_helper_window(is_contained, is_dlg, style, current_pane().is_some(), has_comp));
    if defer_visible {
        style &= !WS_VISIBLE;
    }
    let hwnd = unsafe { hook.call(ex_style, class_name, window_name, style, x, y, w, h, parent, menu, instance, param) };
    if is_contained && hwnd != 0 {
        note_created_window(hwnd as usize, defer_visible);
    } else if hwnd != 0 {
        if asked != (x, y) {
            told_other_placed(hwnd, asked, (x, y), is_dlg);
        } else if is_dlg {
            place_other_window_now(hwnd);
        }
    }
    if defer_visible && hwnd != 0 {
        show_deferred_created_window(hwnd);
    }
    hwnd
}

/// The pane the game's own window is kept in, when `h` is that window.
fn contained(h: isize) -> Option<PaneRect> {
    if h == 0 || h as usize != PRIMARY_HWND.load(Ordering::Relaxed) {
        return None;
    }
    current_pane()
}

/// The `WM_MOVE`s `tell_true_place` posts: one not yet handled (`owed`, when posted)
/// and how many in the second since `since`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct MoveTell {
    owed: Option<Instant>,
    since: Option<Instant>,
    told: u32,
}

static MOVE_TELL: Mutex<MoveTell> = Mutex::new(MoveTell { owed: None, since: None, told: 0 });

/// A posted `WM_MOVE` not handled in this long (a window procedure PeerParty doesn't
/// wrap) no longer holds the next one back.
const MOVE_OWED_FOR: Duration = Duration::from_millis(500);
/// At most this many a second: a game that answers `WM_MOVE` by moving its window again
/// would otherwise go round for good.
const MOVE_TELLS_PER_SECOND: u32 = 8;

/// Pure helper: whether another `WM_MOVE` is posted at `now` (and notes it). Several
/// moves before the first is handled share it; it says where the window is when handled.
fn move_tell_due(t: &mut MoveTell, now: Instant) -> bool {
    if t.owed.is_some_and(|at| now.saturating_duration_since(at) < MOVE_OWED_FOR) {
        return false;
    }
    match t.since {
        Some(s) if now.saturating_duration_since(s) < Duration::from_secs(1) => {
            if t.told >= MOVE_TELLS_PER_SECOND {
                return false;
            }
            t.told += 1;
        }
        _ => {
            t.since = Some(now);
            t.told = 1;
        }
    }
    t.owed = Some(now);
    true
}

/// Pure helper: `WM_MOVE`'s lParam for a client area at `(x, y)` on the screen.
fn move_lparam((x, y): (i32, i32)) -> isize {
    ((x as u16 as u32) | ((y as u16 as u32) << 16)) as i32 as isize
}

/// Where window `h`'s client area starts on the screen.
fn client_origin(h: isize) -> Option<(i32, i32)> {
    let mut pt = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
    (unsafe { windows_sys::Win32::Graphics::Gdi::ClientToScreen(h as HWND, &mut pt) } != 0).then_some((pt.x, pt.y))
}

/// The game moved its window to `asked` and it was kept in its pane instead: if it was
/// already there Windows says nothing, and an engine that keeps the place it asked for
/// as its window's (from its own call, not Windows' answer) places the cursor, its
/// clicks and its `ClipCursor` rect by a window somewhere else, so the mouse misses
/// everything (a pane not at the screen's top left; one there happens to match). A
/// posted `WM_MOVE` says where the window is, after the game's call has returned, just
/// as Windows would have had the window moved. It only says what is true, so a game
/// that already knows changes nothing.
fn tell_true_place(h: isize, asked: (i32, i32)) {
    if !crate::config::screen_on("windowed") {
        return;
    }
    let due = move_tell_due(&mut crate::sys::lock(&MOVE_TELL), Instant::now());
    if !due {
        return;
    }
    let Some(o) = client_origin(h) else { return };
    let ok = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(h as HWND, WM_MOVE, 0, move_lparam(o)) } != 0;
    static TOLD: AtomicUsize = AtomicUsize::new(0);
    if ok && TOLD.fetch_add(1, Ordering::Relaxed) < 3 {
        log!(
            "window: the game asked for its window at ({}, {}); kept in its pane, it's told it's at ({}, {}) (WM_MOVE), so its mouse and cursor clip are worked out from where it is",
            asked.0, asked.1, o.0, o.1
        );
    }
}

/// Says once in the log that the game tried to move its window out of its pane.
fn told_kept(what: &str) {
    static TOLD: AtomicUsize = AtomicUsize::new(0);
    if TOLD.fetch_add(1, Ordering::Relaxed) < 3 {
        log!("window: the game's {what} would take its window out of its pane: kept there");
    }
}

const SWP_NOSIZE: u32 = 0x0001;
const SWP_NOMOVE: u32 = 0x0002;
const SWP_NOZORDER_FLAG: u32 = 0x0004;
const SWP_NOACTIVATE_FLAG: u32 = 0x0010;
const SWP_SHOWWINDOW_FLAG: u32 = 0x0040;
const SWP_HIDEWINDOW_FLAG: u32 = 0x0080;
const SWP_NOSENDCHANGING_FLAG: u32 = 0x0400;

/// Pure helper: a `SetWindowPos` on the game's window in pane `p`: its place and size
/// are the pane's, and it isn't put in front of anything (it stays behind the session's
/// window). Returns the call's x, y, width, height and flags.
pub fn kept_window_pos(p: PaneRect, x: i32, y: i32, cx: i32, cy: i32, flags: u32) -> (i32, i32, i32, i32, u32) {
    let (x, y) = if flags & SWP_NOMOVE == 0 { (p.x, p.y) } else { (x, y) };
    let (cx, cy) = if flags & SWP_NOSIZE == 0 { (clamp_i32(p.width), clamp_i32(p.height)) } else { (cx, cy) };
    (x, y, cx, cy, flags | SWP_NOZORDER_FLAG)
}

/// Pure helper: resolves `(hwnd_insert_after, flags)` for a contained window's
/// `SetWindowPos`. When `SWP_SHOWWINDOW` is set and a live compositor HWND exists
/// (different from `h`), places `h` directly behind `comp` atomically instead of
/// keeping `SWP_NOZORDER` (which leaves a newly created hidden window at `HWND_TOP`).
pub fn kept_window_pos_zorder(h: isize, nflags: u32, comp: isize) -> (isize, u32) {
    if (nflags & SWP_SHOWWINDOW_FLAG) != 0 && comp != 0 && comp != h {
        (comp, (nflags & !SWP_NOZORDER_FLAG) | SWP_NOACTIVATE_FLAG | SWP_NOSENDCHANGING_FLAG)
    } else {
        (0, nflags)
    }
}

/// Pure helper: resolves `(hwnd_insert_after, flags)` for a non-contained, non-dialog
/// top-level helper window's `SetWindowPos` so showing or raising it places it behind
/// the live fullscreen compositor instead of flashing above it.
pub fn helper_window_pos_zorder(h: isize, after: isize, flags: u32, comp: isize) -> (isize, u32) {
    const HWND_NOTOPMOST: isize = -2;
    const HWND_BOTTOM: isize = 1;
    let showing = (flags & SWP_SHOWWINDOW_FLAG) != 0;
    let raising = (flags & SWP_HIDEWINDOW_FLAG) == 0 && (flags & SWP_NOZORDER_FLAG) == 0 && after != HWND_NOTOPMOST && after != HWND_BOTTOM;
    if (showing || raising) && comp != 0 && comp != h {
        (comp, (flags & !SWP_NOZORDER_FLAG) | SWP_NOACTIVATE_FLAG | SWP_NOSENDCHANGING_FLAG)
    } else {
        (after, flags)
    }
}

/// Pure helper: a style the game sets on its window in a pane: no frame, no topmost,
/// no taskbar button.
pub fn kept_style(index: i32, v: u32) -> u32 {
    match index {
        GWL_STYLE => (v & !CHROME_STYLES) | WS_POPUP,
        GWL_EXSTYLE => (v | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE) & !(WS_EX_APPWINDOW | WS_EX_TOPMOST),
        _ => v,
    }
}

/// Pure helper: a `ShowWindow` command on the game's window in a pane: never minimized
/// or maximized (its frames would stop, or it would cover the screen), never activated
/// (it would take the foreground from the session's window).
pub fn kept_show(cmd: i32) -> i32 {
    const SW_SHOWNOACTIVATE_CMD: i32 = 4;
    match cmd {
        // SHOWNORMAL, SHOWMINIMIZED, MAXIMIZE, SHOW, MINIMIZE, SHOWMINNOACTIVE, RESTORE,
        // SHOWDEFAULT, FORCEMINIMIZE.
        1 | 2 | 3 | 5 | 6 | 7 | 9 | 10 | 11 => SW_SHOWNOACTIVATE_CMD,
        c => c,
    }
}

unsafe extern "system" fn detour_set_window_pos(h: isize, after: isize, x: i32, y: i32, cx: i32, cy: i32, flags: u32) -> i32 {
    let Some(hook) = SET_WINDOW_POS.get() else { return 0 };
    if flags & SWP_HIDEWINDOW_FLAG != 0 {
        hand_foreground_on_leaving(h, false);
    } else {
        maybe_promote_contained(h);
    }
    let Some(mut p) = contained(h) else {
        let (nafter, nflags) = if is_sinkable_helper_window(h) {
            helper_window_pos_zorder(h, after, flags, live_compositor_hwnd())
        } else {
            (after, flags)
        };
        if nflags & SWP_NOMOVE == 0 {
            if let Some((nx, ny, is_dlg)) = other_window_place(h, x, y, cx, cy, nflags & SWP_NOSIZE != 0) {
                told_other_placed(h, (x, y), (nx, ny), is_dlg);
                return unsafe { hook.call(h, nafter, nx, ny, cx, cy, nflags) };
            }
        } else if nflags & SWP_SHOWWINDOW_FLAG != 0
            && let Some((from, to, is_dlg)) = current_other_window_place(h)
        {
            told_other_placed(h, from, to, is_dlg);
            return unsafe { hook.call(h, nafter, to.0, to.1, cx, cy, nflags & !SWP_NOMOVE) };
        }
        return unsafe { hook.call(h, nafter, x, y, cx, cy, nflags) };
    };
    let (tw, th) = target_window_size(p, crate::video::fullscreen::frame_window_size());
    (p.width, p.height) = (tw as u32, th as u32);
    let (nx, ny, ncx, ncy, nflags) = kept_window_pos(p, x, y, cx, cy, flags);
    // HWND_NOTOPMOST only takes it down: that one goes through (unless also showing).
    const HWND_NOTOPMOST: isize = -2;
    if after == HWND_NOTOPMOST && (flags & SWP_SHOWWINDOW_FLAG) == 0 {
        return unsafe { hook.call(h, after, nx, ny, ncx, ncy, flags) };
    }
    if (nx, ny, ncx, ncy) != (x, y, cx, cy) || (flags & SWP_NOZORDER_FLAG == 0 && after != 0) {
        told_kept("SetWindowPos");
    }
    let (nafter, nflags) = kept_window_pos_zorder(h, nflags, live_compositor_hwnd());
    let rc = unsafe { hook.call(h, nafter, nx, ny, ncx, ncy, nflags) };
    if flags & SWP_NOMOVE == 0 && (nx, ny) != (x, y) {
        tell_true_place(h, (x, y));
    }
    rc
}

unsafe extern "system" fn detour_move_window(h: isize, x: i32, y: i32, w: i32, ht: i32, repaint: i32) -> i32 {
    let Some(hook) = MOVE_WINDOW.get() else { return 0 };
    maybe_promote_contained(h);
    match contained(h) {
        Some(p) => {
            let (tw, th) = target_window_size(p, crate::video::fullscreen::frame_window_size());
            if (x, y, w, ht) != (p.x, p.y, tw, th) {
                told_kept("MoveWindow");
            }
            let rc = unsafe { hook.call(h, p.x, p.y, tw, th, repaint) };
            if (x, y) != (p.x, p.y) {
                tell_true_place(h, (x, y));
            }
            rc
        }
        None => {
            let (nx, ny) = match other_window_place(h, x, y, w, ht, false) {
                Some((nx, ny, is_dlg)) => {
                    told_other_placed(h, (x, y), (nx, ny), is_dlg);
                    (nx, ny)
                }
                None => (x, y),
            };
            unsafe { hook.call(h, nx, ny, w, ht, repaint) }
        }
    }
}

unsafe extern "system" fn detour_set_window_long_w(h: isize, index: i32, v: i32) -> i32 {
    let Some(hook) = SET_LONG_W.get() else { return 0 };
    // x86's SetWindowLongW is its SetWindowLongPtrW (on x64 it refuses GWL_WNDPROC).
    if cfg!(target_pointer_width = "32")
        && index == GWLP_WNDPROC
        && let Some(prev) = proc_set_by_game(h, true, v as isize)
    {
        return prev as i32;
    }
    if matches!(index, GWL_STYLE | GWL_EXSTYLE) {
        maybe_promote_contained(h);
    }
    let v = if contained(h).is_some() { kept_style(index, v as u32) as i32 } else { v };
    unsafe { hook.call(h, index, v) }
}

unsafe extern "system" fn detour_set_window_long_a(h: isize, index: i32, v: i32) -> i32 {
    let Some(hook) = SET_LONG_A.get() else { return 0 };
    if cfg!(target_pointer_width = "32")
        && index == GWLP_WNDPROC
        && let Some(prev) = proc_set_by_game(h, false, v as isize)
    {
        return prev as i32;
    }
    if matches!(index, GWL_STYLE | GWL_EXSTYLE) {
        maybe_promote_contained(h);
    }
    let v = if contained(h).is_some() { kept_style(index, v as u32) as i32 } else { v };
    unsafe { hook.call(h, index, v) }
}

unsafe extern "system" fn detour_set_window_long_ptr_w(h: isize, index: i32, v: isize) -> isize {
    let Some(hook) = SET_LONG_PTR_W.get() else { return 0 };
    if index == GWLP_WNDPROC
        && let Some(prev) = proc_set_by_game(h, true, v)
    {
        return prev;
    }
    if matches!(index, GWL_STYLE | GWL_EXSTYLE) {
        maybe_promote_contained(h);
    }
    let v = if contained(h).is_some() && matches!(index, GWL_STYLE | GWL_EXSTYLE) { kept_style(index, v as u32) as isize } else { v };
    unsafe { hook.call(h, index, v) }
}

unsafe extern "system" fn detour_set_window_long_ptr_a(h: isize, index: i32, v: isize) -> isize {
    let Some(hook) = SET_LONG_PTR_A.get() else { return 0 };
    if index == GWLP_WNDPROC
        && let Some(prev) = proc_set_by_game(h, false, v)
    {
        return prev;
    }
    if matches!(index, GWL_STYLE | GWL_EXSTYLE) {
        maybe_promote_contained(h);
    }
    let v = if contained(h).is_some() && matches!(index, GWL_STYLE | GWL_EXSTYLE) { kept_style(index, v as u32) as isize } else { v };
    unsafe { hook.call(h, index, v) }
}

unsafe extern "system" fn detour_get_window_long_ptr_w(h: isize, index: i32) -> isize {
    let Some(hook) = GET_LONG_PTR_W.get() else { return 0 };
    if index == GWLP_WNDPROC
        && let Some(p) = proc_seen_by_game(h, true)
    {
        return p;
    }
    unsafe { hook.call(h, index) }
}

unsafe extern "system" fn detour_get_window_long_ptr_a(h: isize, index: i32) -> isize {
    let Some(hook) = GET_LONG_PTR_A.get() else { return 0 };
    if index == GWLP_WNDPROC
        && let Some(p) = proc_seen_by_game(h, false)
    {
        return p;
    }
    unsafe { hook.call(h, index) }
}

thread_local! {
    /// Reentrancy guard shared by `sink_behind_compositor` and `show_behind_compositor`.
    static IN_SINK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Returns the fullscreen compositor HWND if one is known and still a live Win32 window,
/// or `0` otherwise.
fn live_compositor_hwnd() -> isize {
    let comp = crate::input::compositor_hwnd() as usize as isize;
    if comp != 0 && unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindow(comp as HWND) } != 0 {
        comp
    } else {
        0
    }
}

/// Places `h` strictly behind the fullscreen compositor window synchronously (bypassing
/// our `SetWindowPos` detour) whenever a compositor HWND is known and live.
fn place_behind_compositor(h: isize, extra_flags: u32) -> bool {
    if IN_SINK.with(|f| f.replace(true)) {
        return false;
    }
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            IN_SINK.with(|f| f.set(false));
        }
    }
    let _guard = Guard;
    let comp = live_compositor_hwnd();
    if comp == 0 || comp == h {
        return false;
    }
    let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE_FLAG | SWP_NOSENDCHANGING_FLAG | extra_flags;
    let ok = if let Some(swp) = SET_WINDOW_POS.get() {
        unsafe { swp.call(h, comp, 0, 0, 0, 0, flags) }
    } else {
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::SetWindowPos(h as HWND, comp as HWND, 0, 0, 0, 0, flags) }
    };
    ok != 0
}

fn sink_behind_compositor(h: isize) {
    let _ = place_behind_compositor(h, 0);
}

/// Atomically shows `h` directly behind the fullscreen compositor without activating or
/// promoting it to `HWND_TOP`. Returns `true` when performed, or `false` if no live
/// compositor HWND is known yet, `h == comp`, or re-entering.
fn show_behind_compositor(h: isize) -> bool {
    place_behind_compositor(h, SWP_SHOWWINDOW_FLAG)
}

/// Whether `h` is a non-dialog, non-child top-level helper window of this process that
/// should stay behind the live fullscreen compositor during split-screen containment.
fn is_sinkable_helper_window(h: isize) -> bool {
    if h == 0 || current_pane().is_none() || live_compositor_hwnd() == 0 {
        return false;
    }
    let hw = h as HWND;
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hw, &mut pid) };
    if pid != unsafe { GetCurrentProcessId() } {
        return false;
    }
    let owner = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetWindow(hw, windows_sys::Win32::UI::WindowsAndMessaging::GW_OWNER) };
    if !owner.is_null() && is_dialog(owner) {
        return false;
    }
    let style = unsafe { GetWindowLongW(hw, GWL_STYLE) } as u32;
    should_sink_helper_window(false, is_dialog(hw), style, true, true)
}

unsafe extern "system" fn detour_show_window(h: isize, cmd: i32) -> i32 {
    let Some(hook) = SHOW_WINDOW.get() else { return 0 };
    let leaving = show_leaves_front(cmd);
    if !leaving {
        maybe_promote_contained(h);
    }
    let is_contained = contained(h).is_some();
    let cmd = if is_contained {
        let kept = kept_show(cmd);
        if kept != cmd {
            static TOLD: AtomicUsize = AtomicUsize::new(0);
            if TOLD.fetch_add(1, Ordering::Relaxed) < 3 {
                log!("window: the game's ShowWindow({cmd}) on its window is shown without minimizing, maximizing or taking the foreground ({kept})");
            }
        }
        kept
    } else {
        if !leaving {
            place_other_window_now(h);
        }
        cmd
    };
    let sink_helper = !is_contained && !leaving && is_sinkable_helper_window(h);
    if show_leaves_front(cmd) {
        hand_foreground_on_leaving(h, false);
    } else if (is_contained && matches!(cmd, SW_SHOWNOACTIVATE | 8))
        || (sink_helper && matches!(cmd, 1 | 3 | 4 | 5 | 8 | 9 | 10))
    {
        // Atomically show behind the compositor when not minimized so `ShowWindow` never
        // promotes a newly shown window to `HWND_TOP` above the fullscreen compositor.
        if unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsIconic(h as HWND) } == 0 {
            let was_visible = unsafe { IsWindowVisible(h as HWND) } != 0;
            if IN_SINK.with(|f| f.get()) || show_behind_compositor(h) {
                return i32::from(was_visible);
            }
        }
        sink_behind_compositor(h);
    }
    let rc = unsafe { hook.call(h, cmd) };
    if (is_contained || sink_helper) && !show_leaves_front(cmd) {
        sink_behind_compositor(h);
    }
    rc
}

unsafe extern "system" fn detour_destroy_window(h: isize) -> i32 {
    let Some(hook) = DESTROY_WINDOW.get() else { return 0 };
    VIRTUAL_CAPTURE.with(|c| if c.get() == h as isize { c.set(0); });
    hand_foreground_on_leaving(h, true);
    let rc = unsafe { hook.call(h) };
    if rc != 0 {
        forget_window(h as usize);
    }
    rc
}

/// Pure helper: whether `ShowWindow(cmd)` takes a window off the screen or minimizes it
/// (hide, show minimized, minimize, show minimized without activating, force minimize),
/// which moves the foreground on when it's the window in front.
pub fn show_leaves_front(cmd: i32) -> bool {
    matches!(cmd, 0 | 2 | 6 | 7 | 11)
}

/// The game is closing, hiding or minimizing window `h` while it's the window in front
/// (a splash screen going once the game's own window is up, a launcher window): Windows
/// then activates the next window down that can be activated, and the games' windows in
/// their panes can't be (they're kept from it), so a program behind the session's window
/// (a folder window, an editor) took the foreground and every game lost the keyboard.
/// Being the program in front, this copy may hand the foreground to the session's window
/// first. Nothing is done for a window that isn't in front, or outside a split-screen
/// session, so nothing is taken from another program. `destroying`: `DestroyWindow`,
/// which only the window's own thread can do.
fn hand_foreground_on_leaving(h: isize, destroying: bool) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{IsWindow, SetForegroundWindow};
    if h == 0 || current_pane().is_none() {
        return;
    }
    let real = match GET_FOREGROUND.get() {
        Some(f) => unsafe { f.call() },
        None => unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() as isize },
    };
    if real != h {
        return;
    }
    if destroying && unsafe { GetWindowThreadProcessId(h as HWND, std::ptr::null_mut()) } != unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() } {
        return;
    }
    let comp = crate::input::compositor_hwnd() as usize as isize;
    if comp == 0 || comp == h || unsafe { IsWindow(comp as HWND) } == 0 {
        return;
    }
    // The session's window is the launcher's, another program's.
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(comp as HWND, &mut pid) };
    if pid == 0 || pid == unsafe { GetCurrentProcessId() } {
        return;
    }
    let ok = match SET_FOREGROUND.get() {
        Some(f) => unsafe { f.call(comp) != 0 },
        None => unsafe { SetForegroundWindow(comp as HWND) != 0 },
    };
    static TOLD: AtomicUsize = AtomicUsize::new(0);
    if TOLD.fetch_add(1, Ordering::Relaxed) < 5 {
        log!(
            "window: the game takes its window 0x{h:x} away while it's in front ({}): {}",
            if destroying { "closed" } else { "hidden or minimized" },
            if ok {
                "the session's window was handed the foreground first, so Windows doesn't hand it to a program behind the session"
            } else {
                "handing the session's window the foreground first failed"
            }
        );
    }
}

/// Pure helper: where a window the game places at `(x, y)`, `w`x`h`, goes on the real
/// screen, when its copy is told the screen is `screen` at the top left (what
/// `GetMonitorInfo` and `GetSystemMetrics` say in a pane): a window placed inside that
/// screen (a splash screen centred on it) is moved by the pane's place, so it shows over
/// its own pane rather than the first one. None: it's left where it is: the pane is at
/// the top left already, the window isn't inside that screen, or the pane overlaps that
/// screen (where a place worked out from it can't be told from a real one).
pub fn pane_place(p: PaneRect, screen: (u32, u32), x: i32, y: i32, w: i32, h: i32) -> Option<(i32, i32)> {
    if p.x == 0 && p.y == 0 {
        return None;
    }
    let (sw, sh) = (clamp_i32(screen.0), clamp_i32(screen.1));
    if sw <= 0 || sh <= 0 {
        return None;
    }
    let (pw, ph) = (clamp_i32(p.width), clamp_i32(p.height));
    let overlaps = p.x < sw && p.y < sh && p.x.saturating_add(pw) > 0 && p.y.saturating_add(ph) > 0;
    if overlaps {
        return None;
    }
    let (w, h) = (w.max(0), h.max(0));
    let inside = x >= 0 && y >= 0 && x.saturating_add(w) <= sw && y.saturating_add(h) <= sh;
    inside.then(|| (x.saturating_add(p.x), y.saturating_add(p.y)))
}

/// Pure helper: where a dialog box (`#32770`, including a splash dialog) placed at
/// `(x, y)` of size `w`x`h` goes for a copy in pane `p`. Shifts by the pane's origin
/// when placed on the spoofed screen (`pane_place`), and otherwise centres it in `p`
/// whenever its bounds fall outside `p` (for instance `DS_CENTER` centring on the whole
/// monitor across panes, or default placement at the desktop origin). Returns `None`
/// when it is already inside its pane or already at its clamped position.
pub fn dialog_pane_place(p: PaneRect, screen: (u32, u32), x: i32, y: i32, w: i32, h: i32) -> Option<(i32, i32)> {
    if let Some(to) = pane_place(p, screen, x, y, w, h) {
        return Some(to);
    }
    let (pw, ph) = (clamp_i32(p.width), clamp_i32(p.height));
    if pw <= 0 || ph <= 0 || w <= 0 || h <= 0 {
        return None;
    }
    let inside = x >= p.x
        && y >= p.y
        && x.saturating_add(w) <= p.x.saturating_add(pw)
        && y.saturating_add(h) <= p.y.saturating_add(ph);
    if inside {
        return None;
    }
    let cx = p.x.saturating_add((pw - w).max(0) / 2);
    let cy = p.y.saturating_add((ph - h).max(0) / 2);
    ((cx, cy) != (x, y)).then_some((cx, cy))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OtherWindow {
    Top,
    Dialog,
}

/// Window `h` is one of this copy's own top-level windows that isn't kept in the pane:
/// either an unowned top-level window (such as a custom splash screen) or a `#32770`
/// dialog box (which includes dialog-based splash screens and startup prompts).
fn other_top_window(h: isize) -> Option<OtherWindow> {
    if h == 0 || h as usize == PRIMARY_HWND.load(Ordering::Relaxed) {
        return None;
    }
    let hw = h as HWND;
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hw, &mut pid) };
    if pid != unsafe { GetCurrentProcessId() } {
        return None;
    }
    let style = unsafe { GetWindowLongW(hw, GWL_STYLE) } as u32;
    if style & WS_CHILD != 0 {
        return None;
    }
    if is_dialog(hw) {
        return Some(OtherWindow::Dialog);
    }
    unsafe { GetWindow(hw, GW_OWNER) }.is_null().then_some(OtherWindow::Top)
}

/// Where the game's other window `h` (`other_top_window`) goes when it's placed at
/// `(x, y)` (`pane_place` or `dialog_pane_place`); `size_kept`: its size is its own
/// (`SWP_NOSIZE`). Returns `(new_x, new_y, is_dialog)`.
fn other_window_place(h: isize, x: i32, y: i32, w: i32, ht: i32, size_kept: bool) -> Option<(i32, i32, bool)> {
    let p = current_pane()?;
    let kind = other_top_window(h)?;
    if kind == OtherWindow::Top && p.x == 0 && p.y == 0 {
        return None;
    }
    let screen = match kind {
        OtherWindow::Top => screen_for_caller()?,
        OtherWindow::Dialog => screen_for_caller().unwrap_or((p.width, p.height)),
    };
    let (w, ht) = if size_kept {
        let mut r: RECT = unsafe { std::mem::zeroed() };
        if unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect(h as HWND, &mut r) } == 0 {
            return None;
        }
        (r.right - r.left, r.bottom - r.top)
    } else {
        (w, ht)
    };
    let to = match kind {
        OtherWindow::Top => pane_place(p, screen, x, y, w, ht)?,
        OtherWindow::Dialog => dialog_pane_place(p, screen, x, y, w, ht)?,
    };
    Some((to.0, to.1, kind == OtherWindow::Dialog))
}

/// Checks window `h`'s current screen rectangle against `other_window_place`. Returns
/// `(from, to, is_dialog)` when it should move over its own pane.
fn current_other_window_place(h: isize) -> Option<((i32, i32), (i32, i32), bool)> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsIconic};
    if h == 0 || unsafe { IsIconic(h as HWND) } != 0 {
        return None;
    }
    let mut r: RECT = unsafe { std::mem::zeroed() };
    if unsafe { GetWindowRect(h as HWND, &mut r) } == 0 {
        return None;
    }
    let (w, ht) = (r.right - r.left, r.bottom - r.top);
    let (nx, ny, is_dlg) = other_window_place(h, r.left, r.top, w, ht, false)?;
    Some(((r.left, r.top), (nx, ny), is_dlg))
}

/// Synchronously moves an already-created non-pane window (such as a `#32770` splash
/// dialog created via `CreateDialogParam*` or shown via `ShowWindow`) onto its own pane
/// on the game's own thread, so it appears over its pane immediately even if the thread
/// then blocks loading without pumping messages.
fn place_other_window_now(h: isize) {
    let Some((from, to, is_dlg)) = current_other_window_place(h) else { return };
    let flags = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
    match SET_WINDOW_POS.get() {
        Some(f) => unsafe { f.call(h, 0, to.0, to.1, 0, 0, flags) },
        None => unsafe { SetWindowPos(h as HWND, std::ptr::null_mut(), to.0, to.1, 0, 0, flags) },
    };
    told_other_placed(h, from, to, is_dlg);
}

unsafe extern "system" fn detour_create_dialog_param_w(
    instance: isize,
    template: *const u16,
    parent: isize,
    dlg_proc: isize,
    init_param: isize,
) -> isize {
    let Some(hook) = CREATE_DIALOG_PARAM_W.get() else { return 0 };
    let hwnd = unsafe { hook.call(instance, template, parent, dlg_proc, init_param) };
    if hwnd != 0 {
        place_other_window_now(hwnd);
    }
    hwnd
}

unsafe extern "system" fn detour_create_dialog_param_a(
    instance: isize,
    template: *const u8,
    parent: isize,
    dlg_proc: isize,
    init_param: isize,
) -> isize {
    let Some(hook) = CREATE_DIALOG_PARAM_A.get() else { return 0 };
    let hwnd = unsafe { hook.call(instance, template, parent, dlg_proc, init_param) };
    if hwnd != 0 {
        place_other_window_now(hwnd);
    }
    hwnd
}

unsafe extern "system" fn detour_create_dialog_indirect_param_w(
    instance: isize,
    template: *const u8,
    parent: isize,
    dlg_proc: isize,
    init_param: isize,
) -> isize {
    let Some(hook) = CREATE_DIALOG_INDIRECT_PARAM_W.get() else { return 0 };
    let hwnd = unsafe { hook.call(instance, template, parent, dlg_proc, init_param) };
    if hwnd != 0 {
        place_other_window_now(hwnd);
    }
    hwnd
}

unsafe extern "system" fn detour_create_dialog_indirect_param_a(
    instance: isize,
    template: *const u8,
    parent: isize,
    dlg_proc: isize,
    init_param: isize,
) -> isize {
    let Some(hook) = CREATE_DIALOG_INDIRECT_PARAM_A.get() else { return 0 };
    let hwnd = unsafe { hook.call(instance, template, parent, dlg_proc, init_param) };
    if hwnd != 0 {
        place_other_window_now(hwnd);
    }
    hwnd
}

/// A top-level window the game makes that isn't put in the pane (a splash screen, which
/// is a tool window or dialog): placed by the screen it's told of, it's put over its own
/// pane (`pane_place` / `dialog_pane_place`).
fn place_other_created(style: u32, is_dlg: bool, x: &mut i32, y: &mut i32, w: i32, h: i32, parent: isize) {
    const CW_USEDEFAULT: i32 = i32::MIN;
    if (!is_dlg && parent != 0) || style & WS_CHILD != 0 || *x == CW_USEDEFAULT || *y == CW_USEDEFAULT {
        return;
    }
    let Some(p) = current_pane() else { return };
    if !is_dlg && p.x == 0 && p.y == 0 {
        return;
    }
    let Some(screen) = (if is_dlg { Some(screen_for_caller().unwrap_or((p.width, p.height))) } else { screen_for_caller() }) else { return };
    let size = |v: i32| if v == CW_USEDEFAULT { 0 } else { v };
    let to = if is_dlg {
        dialog_pane_place(p, screen, *x, *y, size(w), size(h))
    } else {
        pane_place(p, screen, *x, *y, size(w), size(h))
    };
    if let Some(to) = to {
        (*x, *y) = to;
    }
}

/// Says in the log (the first few times) that the game's other window or dialog/splash
/// was put over its own pane.
fn told_other_placed(h: isize, from: (i32, i32), to: (i32, i32), is_dlg: bool) {
    if is_dlg {
        static TOLD_DLG: AtomicUsize = AtomicUsize::new(0);
        if TOLD_DLG.fetch_add(1, Ordering::Relaxed) < 5 {
            log!(
                "window: the game placed its dialog/splash 0x{h:x} at ({}, {}): put at ({}, {}), over its own pane",
                from.0, from.1, to.0, to.1
            );
        }
        return;
    }
    static TOLD: AtomicUsize = AtomicUsize::new(0);
    if TOLD.fetch_add(1, Ordering::Relaxed) < 5 {
        log!(
            "window: the game placed its other window 0x{h:x} (not the one in the pane, such as a splash screen) at ({}, {}) on the screen it's told of: put at ({}, {}), over its own pane",
            from.0, from.1, to.0, to.1
        );
    }
}

/// `EnumDisplaySettingsExW/A`: as `EnumDisplaySettingsW/A`, the pane's size.
unsafe extern "system" fn detour_enum_display_ex_w(dev: *const u16, mode: u32, dm: *mut u8, flags: u32) -> i32 {
    let Some(h) = ENUM_DISP_EX_W.get() else { return 0 };
    if let Some(r) = pane_mode(display_key_w(dev), true, mode, dm, |i, b| unsafe { h.call(dev, i, b, flags) }) {
        return r;
    }
    let ok = unsafe { h.call(dev, mode, dm, flags) };
    if ok != 0 {
        patch_devmode(mode, dm, DEVMODEW_SIZE, DEVMODEW_PELS_WIDTH, DEVMODEW_PELS_HEIGHT);
    }
    ok
}

unsafe extern "system" fn detour_enum_display_ex_a(dev: *const u8, mode: u32, dm: *mut u8, flags: u32) -> i32 {
    let Some(h) = ENUM_DISP_EX_A.get() else { return 0 };
    if let Some(r) = pane_mode(display_key_a(dev), false, mode, dm, |i, b| unsafe { h.call(dev, i, b, flags) }) {
        return r;
    }
    let ok = unsafe { h.call(dev, mode, dm, flags) };
    if ok != 0 {
        patch_devmode(mode, dm, DEVMODEA_SIZE, DEVMODEA_PELS_WIDTH, DEVMODEA_PELS_HEIGHT);
    }
    ok
}

unsafe extern "system" fn detour_get_system_metrics_for_dpi(index: i32, dpi: u32) -> i32 {
    let real = GET_METRICS_DPI.get().map_or(0, |h| unsafe { h.call(index, dpi) });
    if !spoofed_metric(index) {
        return real;
    }
    spoof_system_metric(index, real, screen_for_caller())
}

type MonitorEnumProc = unsafe extern "system" fn(isize, isize, *mut RECT, isize) -> i32;

/// The monitor holding the current split-screen pane (the single monitor
/// `detour_enum_display_monitors` exposes to the game), or `None` outside a pane.
pub(crate) fn pane_monitor() -> Option<isize> {
    let pane = current_pane()?;
    let at = windows_sys::Win32::Foundation::POINT {
        x: pane.x.saturating_add(clamp_i32(pane.width / 2)),
        y: pane.y.saturating_add(clamp_i32(pane.height / 2)),
    };
    // MONITOR_DEFAULTTOPRIMARY.
    let mon = unsafe { windows_sys::Win32::Graphics::Gdi::MonitorFromPoint(at, 1) } as isize;
    (mon != 0).then_some(mon)
}

/// The Win32 display device name (such as `\\.\DISPLAY1`) of `mon`, read past
/// PeerParty's `GetMonitorInfoA` detour.
pub(crate) fn monitor_device_name(mon: isize) -> Option<[u8; 32]> {
    if mon == 0 {
        return None;
    }
    let mut info = MonitorInfoExA {
        base: MonitorInfo {
            cb_size: std::mem::size_of::<MonitorInfoExA>() as u32,
            rc_monitor: RECT { left: 0, top: 0, right: 0, bottom: 0 },
            rc_work: RECT { left: 0, top: 0, right: 0, bottom: 0 },
            dw_flags: 0,
        },
        sz_device: [0u8; 32],
    };
    let ok = match MONITOR_INFO_A.get() {
        Some(h) => unsafe { h.call(mon, &mut info.base) },
        None => unsafe { windows_sys::Win32::Graphics::Gdi::GetMonitorInfoA(mon as _, (&mut info.base as *mut MonitorInfo).cast()) },
    };
    (ok != 0 && info.sz_device[0] != 0).then_some(info.sz_device)
}

/// `EnumDisplayMonitors` of the whole desktop in a pane: one monitor, the one the pane
/// is on, the pane's size (as `GetMonitorInfo` says it). A game that lists monitors to
/// pick the biggest, or to span them, finds only its pane.
unsafe extern "system" fn detour_enum_display_monitors(hdc: isize, clip: *const RECT, f: Option<MonitorEnumProc>, data: isize) -> i32 {
    let Some(hook) = ENUM_MONITORS.get() else { return 0 };
    let (Some(mon), Some((w, h)), Some(f)) = (pane_monitor(), screen_for_caller(), f) else {
        return unsafe { hook.call(hdc, clip, f, data) };
    };
    if hdc != 0 || !clip.is_null() {
        return unsafe { hook.call(hdc, clip, Some(f), data) };
    }
    let mut r = RECT { left: 0, top: 0, right: clamp_i32(w), bottom: clamp_i32(h) };
    unsafe { f(mon, 0, &mut r, data) };
    1
}

#[cfg(test)]
mod tests {
    use super::*;
    use peerparty_protocol::session::InstanceId;

    #[test]
    fn monitor_info_ex_a_layout_matches_win32_abi() {
        assert_eq!(std::mem::size_of::<MonitorInfo>(), 40);
        assert_eq!(std::mem::size_of::<MonitorInfoExA>(), 72);
        assert_eq!(std::mem::offset_of!(MonitorInfoExA, sz_device), 40);
        assert_eq!(monitor_device_name(0), None);
    }

    #[test]
    fn a_split_screen_copy_is_never_told_the_mouse_left() {
        assert_eq!(track_mouse_flags(TME_LEAVE, true), None, "nothing left to ask");
        assert_eq!(track_mouse_flags(TME_LEAVE | 0x0001, true), Some(0x0001), "hover stays");
        assert_eq!(track_mouse_flags(TME_LEAVE | 0x0010, true), None, "non-client leave alone");
        assert_eq!(track_mouse_flags(TME_LEAVE | TME_CANCEL, true), Some(TME_LEAVE | TME_CANCEL));
        assert_eq!(track_mouse_flags(TME_LEAVE | TME_QUERY, true), Some(TME_LEAVE | TME_QUERY));
        assert_eq!(track_mouse_flags(TME_LEAVE, false), Some(TME_LEAVE), "a copy alone: as asked");
    }

    #[test]
    fn another_window_placed_on_the_screen_a_copy_is_told_of_goes_over_its_pane() {
        let right = PaneRect { x: 1720, y: 0, width: 1720, height: 1440 };
        // Centred on the 1720x1440 screen the copy is told of: over its own pane.
        assert_eq!(pane_place(right, (1720, 1440), 459, 529, 802, 382), Some((2179, 529)));
        // Already on its pane (a place worked out from the real screen): left there.
        assert_eq!(pane_place(right, (1720, 1440), 2179, 529, 802, 382), None);
        // Not inside the screen it's told of.
        assert_eq!(pane_place(right, (1720, 1440), -10, 0, 802, 382), None);
        assert_eq!(pane_place(right, (1720, 1440), 1000, 0, 802, 382), None);
        // The first pane, at the top left: nothing to move.
        assert_eq!(pane_place(PaneRect { x: 0, y: 0, width: 1720, height: 1440 }, (1720, 1440), 459, 529, 802, 382), None);
        // A lower pane of a 2x2 grid.
        let lower = PaneRect { x: 0, y: 720, width: 1720, height: 720 };
        assert_eq!(pane_place(lower, (1720, 720), 100, 100, 400, 200), Some((100, 820)));
        // A pane overlapping the screen it's told of: places can't be told apart.
        let overlap = PaneRect { x: 500, y: 0, width: 1720, height: 1440 };
        assert_eq!(pane_place(overlap, (1720, 1440), 459, 529, 802, 382), None);
        // A pane on a second monitor, its own first pane included.
        let second = PaneRect { x: 3440, y: 0, width: 1720, height: 1440 };
        assert_eq!(pane_place(second, (1720, 1440), 0, 0, 1720, 1440), Some((3440, 0)));
    }

    #[test]
    fn dialog_or_splash_dialog_is_kept_over_its_own_pane() {
        let left = PaneRect { x: 0, y: 0, width: 1720, height: 1440 };
        let right = PaneRect { x: 1720, y: 0, width: 1720, height: 1440 };
        // Splash dialog centred on the spoofed 1720x1440 screen for pane 2 -> pane 2's centre.
        assert_eq!(dialog_pane_place(right, (1720, 1440), 575, 490, 570, 460), Some((2295, 490)));
        // Already inside pane 2 -> untouched (idempotent).
        assert_eq!(dialog_pane_place(right, (1720, 1440), 2295, 490, 570, 460), None);
        // DS_CENTER on a 3440x1440 monitor straddles the seam at (1435, 490) -> centred in own pane.
        assert_eq!(dialog_pane_place(right, (1720, 1440), 1435, 490, 570, 460), Some((2295, 490)));
        assert_eq!(dialog_pane_place(left, (1720, 1440), 1435, 490, 570, 460), Some((575, 490)));
        // Already inside pane 1 -> untouched.
        assert_eq!(dialog_pane_place(left, (1720, 1440), 575, 490, 570, 460), None);
        // Wider than its pane: clamped to pane's left, then idempotent.
        assert_eq!(dialog_pane_place(right, (1720, 1440), 0, 100, 1900, 400), Some((1720, 520)));
        assert_eq!(dialog_pane_place(right, (1720, 1440), 1720, 520, 1900, 400), None);
        // Zero size: only shifts via pane_place, never invents a centre.
        assert_eq!(dialog_pane_place(left, (1720, 1440), 1800, 0, 0, 0), None);
    }

    #[test]
    fn dialog_class_recognizes_atom_and_string_safely() {
        assert!(is_dialog_class_w(DIALOG_CLASS_ATOM as *const u16));
        assert!(is_dialog_class_a(DIALOG_CLASS_ATOM as *const u8));
        assert!(!is_dialog_class_w(std::ptr::null()));
        assert!(!is_dialog_class_a(std::ptr::null()));
        assert!(!is_dialog_class_w(0x1234 as *const u16));
        assert!(!is_dialog_class_a(0x1234 as *const u8));
        assert!(is_dialog_class_w(wide("#32770").as_ptr()));
        assert!(!is_dialog_class_w(wide("#3277").as_ptr()));
        assert!(!is_dialog_class_w(wide("#327701").as_ptr()));
        assert!(!is_dialog_class_w(wide("A").as_ptr()));
        assert!(is_dialog_class_a(b"#32770\0".as_ptr()));
        assert!(!is_dialog_class_a(b"#3277\0".as_ptr()));
        assert!(!is_dialog_class_a(b"#327701\0".as_ptr()));
        assert!(!is_dialog_class_a(b"A\0".as_ptr()));
    }

    #[test]
    fn created_window_promotes_over_hidden_helper_but_never_visible_or_drawn() {
        // First window claims an empty primary even while hidden.
        assert!(should_promote_created(0, false, false, 0x10, false, false));
        // A second hidden window does not displace a hidden primary until shown/configured.
        assert!(!should_promote_created(0x10, false, false, 0x20, false, false));
        // A visible or actively configured window replaces an earlier hidden helper window.
        assert!(should_promote_created(0x10, false, false, 0x20, true, false));
        assert!(should_promote_created(0x10, false, false, 0x20, false, true));
        // Never replaces a visible primary or a graphics-confirmed primary.
        assert!(!should_promote_created(0x10, true, false, 0x20, true, true));
        assert!(!should_promote_created(0x10, false, true, 0x20, true, true));
        // Same or null candidate is a no-op.
        assert!(!should_promote_created(0x10, false, false, 0x10, true, true));
        assert!(!should_promote_created(0, false, false, 0, true, true));
    }

    #[test]
    fn foreground_call_is_spoofed_only_for_contained_window_with_focus_spoof() {
        assert!(spoof_foreground_call(true, true));
        assert!(!spoof_foreground_call(true, false));
        assert!(!spoof_foreground_call(false, true));
        assert!(!spoof_foreground_call(false, false));
    }

    #[test]
    fn a_window_hidden_or_minimized_leaves_the_front() {
        for cmd in [0, 2, 6, 7, 11] {
            assert!(show_leaves_front(cmd), "{cmd}");
        }
        for cmd in [1, 3, 4, 5, 8, 9, 10] {
            assert!(!show_leaves_front(cmd), "{cmd}");
        }
    }

    #[test]
    fn viewport_prefers_explicit_virtual_size_over_pane() {
        let mut spec = InstanceSpec::solo(InstanceId(0), 0);
        assert_eq!(viewport_of(&spec), None);
        spec.pane = Some(PaneRect { x: 0, y: 0, width: 960, height: 1080 });
        assert_eq!(viewport_of(&spec), Some((960, 1080)));
        spec.virtual_width = Some(1920);
        spec.virtual_height = Some(1080);
        assert_eq!(viewport_of(&spec), Some((1920, 1080)));
        spec.virtual_width = Some(0);
        assert_eq!(viewport_of(&spec), None, "zero dimension is ignored");
    }

    #[test]
    fn system_metrics_spoof_only_screen_dimensions() {
        assert_eq!(spoof_system_metric(SM_CXSCREEN, 2560, Some((960, 540))), 960);
        assert_eq!(spoof_system_metric(SM_CYSCREEN, 1440, Some((960, 540))), 540);
        assert_eq!(spoof_system_metric(SM_CXVIRTUALSCREEN, 5120, Some((960, 540))), 960);
        assert_eq!(spoof_system_metric(SM_CYVIRTUALSCREEN, 1440, Some((960, 540))), 540);
        assert_eq!(spoof_system_metric(5, 1, Some((960, 540))), 1, "unrelated metrics stay real");
        assert_eq!(spoof_system_metric(SM_CXSCREEN, 2560, None), 2560);
        // The detours' quick check passes every metric the helper changes.
        for i in 0..200 {
            if spoof_system_metric(i, -7, Some((960, 540))) != -7 {
                assert!(spoofed_metric(i), "metric {i}");
            }
        }
    }

    #[test]
    fn focus_spoofing_preserves_own_window_and_masks_loss() {
        assert_eq!(spoof_focus_hwnd(0x100, false, 0x200, true), 0x200);
        assert_eq!(spoof_focus_hwnd(0, false, 0x200, true), 0x200);
        assert_eq!(spoof_focus_hwnd(0x300, true, 0x200, true), 0x300, "another window of ours stays focused");
        assert_eq!(spoof_focus_hwnd(0x100, false, 0x200, false), 0x100, "off leaves real focus alone");
        assert!(should_suppress_focus_loss(WM_KILLFOCUS, 0, true));
        assert!(should_suppress_focus_loss(WM_ACTIVATE, 0, true));
        assert!(!should_suppress_focus_loss(WM_ACTIVATE, 1, true));
        assert!(should_suppress_focus_loss(WM_ACTIVATEAPP, 0, true));
        assert!(!should_suppress_focus_loss(WM_ACTIVATEAPP, 1, true));
        assert!(!should_suppress_focus_loss(WM_KILLFOCUS, 0, false));
    }

    #[test]
    fn containment_targets_only_top_level_game_windows() {
        assert!(should_contain_created_window(0, WS_OVERLAPPEDWINDOW, 1920, 1080, 0));
        assert!(should_contain_created_window(0, WS_POPUP, 1280, 720, 0));
        assert!(should_contain_created_window(0, WS_OVERLAPPEDWINDOW, i32::MIN, i32::MIN, 0));
        assert!(!should_contain_created_window(0, WS_CHILD, 1920, 1080, 0));
        assert!(!should_contain_created_window(0, WS_OVERLAPPEDWINDOW, 1920, 1080, 0x1234));
        assert!(!should_contain_created_window(WS_EX_TOOLWINDOW, WS_POPUP, 1920, 1080, 0));
        assert!(!should_contain_created_window(0, WS_POPUP, 64, 64, 0));
    }

    #[test]
    fn create_visible_is_deferred_only_for_contained_top_level_windows_with_live_compositor() {
        assert!(should_defer_create_visible(true, WS_POPUP | WS_VISIBLE, true));
        assert!(!should_defer_create_visible(true, WS_POPUP, true), "not WS_VISIBLE");
        assert!(!should_defer_create_visible(true, WS_CHILD | WS_VISIBLE, true), "child window");
        assert!(!should_defer_create_visible(true, WS_POPUP | WS_VISIBLE, false), "no live compositor");
        assert!(!should_defer_create_visible(false, WS_POPUP | WS_VISIBLE, true), "not contained");
    }

    #[test]
    fn show_behind_compositor_returns_false_without_live_compositor() {
        assert_eq!(live_compositor_hwnd(), 0);
        assert!(!show_behind_compositor(0x1234));
    }

    /// The game's own moves, styles and show commands on its window keep it in its pane.
    #[test]
    fn the_window_stays_in_its_pane() {
        let p = PaneRect { x: 960, y: 0, width: 960, height: 1080 };
        assert_eq!(kept_window_pos(p, 0, 0, 1920, 1080, 0), (960, 0, 960, 1080, SWP_NOZORDER_FLAG));
        assert_eq!(kept_window_pos(p, 5, 6, 7, 8, SWP_NOMOVE | SWP_NOSIZE), (5, 6, 7, 8, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER_FLAG), "only the z-order");
        assert_eq!(kept_style(GWL_STYLE, WS_OVERLAPPEDWINDOW) & (WS_CAPTION | WS_THICKFRAME | WS_POPUP), WS_POPUP);
        let ex = kept_style(GWL_EXSTYLE, WS_EX_TOPMOST | WS_EX_APPWINDOW);
        assert_eq!(ex & (WS_EX_TOPMOST | WS_EX_APPWINDOW | WS_EX_TOOLWINDOW), WS_EX_TOOLWINDOW);
        assert_eq!(kept_style(-21, 7), 7, "GWLP_USERDATA is the game's");
        assert_eq!((kept_show(6), kept_show(3), kept_show(5), kept_show(0), kept_show(8)), (4, 4, 4, 0, 8));
    }

    /// A window kept in its pane is told where it is once per burst of moves, and never
    /// more than `MOVE_TELLS_PER_SECOND` times a second.
    #[test]
    fn a_kept_window_is_told_its_place_without_going_round() {
        let t0 = Instant::now();
        let mut t = MoveTell::default();
        assert!(move_tell_due(&mut t, t0));
        assert!(!move_tell_due(&mut t, t0 + Duration::from_millis(5)), "one is owed: it says where the window is then");
        t.owed = None;
        assert!(move_tell_due(&mut t, t0 + Duration::from_millis(10)), "handled: the next move is told");
        assert!(move_tell_due(&mut t, t0 + MOVE_OWED_FOR + Duration::from_millis(20)), "never handled: no longer held back");
        let mut u = MoveTell::default();
        let told = (0..20u64).filter(|i| {
            let due = move_tell_due(&mut u, t0 + Duration::from_millis(i * 10));
            u.owed = None;
            due
        });
        assert_eq!(told.count(), MOVE_TELLS_PER_SECOND as usize);
        assert!(move_tell_due(&mut u, t0 + Duration::from_millis(1100)), "a second on");
        assert_eq!(move_lparam((1720, 0)), 1720);
        assert_eq!(move_lparam((-8, 30)), ((0xfff8u32) | (30 << 16)) as isize);
    }

    const TEST_MSG: u32 = 0x0400 + 0x2d1;

    thread_local! {
        /// What the test class's procedure calls on (0: Windows' default), and how often
        /// it and the subclass procedure saw `TEST_MSG`.
        static CLASS_PREV: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
        static CLASS_SEEN: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
        static SUB_PREV: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
        static SUB_SEEN: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }

    fn call_on(prev: isize, h: HWND, m: u32, w: usize, l: isize) -> isize {
        use windows_sys::Win32::UI::WindowsAndMessaging::{CallWindowProcW, DefWindowProcW, WNDPROC};
        if prev == 0 {
            return unsafe { DefWindowProcW(h, m, w, l) };
        }
        unsafe { CallWindowProcW(std::mem::transmute::<isize, WNDPROC>(prev), h, m, w, l) }
    }

    /// A class procedure that subclasses the way SDL2 does: what it found in the window
    /// after creating it, if not itself, is called after it for every message.
    unsafe extern "system" fn class_proc(h: HWND, m: u32, w: usize, l: isize) -> isize {
        if m == TEST_MSG {
            CLASS_SEEN.with(|c| c.set(c.get() + 1));
        }
        call_on(CLASS_PREV.with(|c| c.get()), h, m, w, l)
    }

    unsafe extern "system" fn sub_proc(h: HWND, m: u32, w: usize, l: isize) -> isize {
        if m == TEST_MSG {
            SUB_SEEN.with(|c| c.set(c.get() + 1));
        }
        call_on(SUB_PREV.with(|c| c.get()), h, m, w, l)
    }

    fn class_window() -> HWND {
        use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, RegisterClassW, WNDCLASSW};
        static CLASS: Once = Once::new();
        let name = wide("PeerPartyTestChain");
        CLASS.call_once(|| {
            let wc = WNDCLASSW {
                style: 0,
                lpfnWndProc: Some(class_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()) },
                hIcon: std::ptr::null_mut(),
                hCursor: std::ptr::null_mut(),
                hbrBackground: std::ptr::null_mut(),
                lpszMenuName: std::ptr::null(),
                lpszClassName: name.as_ptr(),
            };
            assert_ne!(unsafe { RegisterClassW(&wc) }, 0);
        });
        CLASS_PREV.with(|c| c.set(0));
        CLASS_SEEN.with(|c| c.set(0));
        SUB_PREV.with(|c| c.set(0));
        SUB_SEEN.with(|c| c.set(0));
        let h = unsafe { CreateWindowExW(0, name.as_ptr(), name.as_ptr(), WS_POPUP, 0, 0, 64, 64, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null()) };
        assert!(!h.is_null());
        h
    }

    fn send_test(h: HWND) {
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(h, TEST_MSG, 7, 9) };
    }

    /// A window wrapped behind another is posted the focus gain, in the order the session
    /// posts it; the window in front isn't.
    #[test]
    fn a_window_wrapped_behind_another_is_told_it_is_active() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MSG, PM_REMOVE, PeekMessageW};
        let h = class_window();
        let mut posted = Vec::new();
        let drain = |posted: &mut Vec<(u32, usize)>| {
            let mut msg: MSG = unsafe { std::mem::zeroed() };
            while unsafe { PeekMessageW(&mut msg, h, 0, 0, PM_REMOVE) } != 0 {
                if matches!(msg.message, WM_ACTIVATEAPP | WM_ACTIVATE | WM_SETFOCUS) {
                    posted.push((msg.message, msg.wParam));
                }
            }
        };
        drain(&mut posted);
        posted.clear();
        assert_eq!(post_active_unless_front(h as usize, h as usize), None, "the window in front has the focus already");
        drain(&mut posted);
        assert!(posted.is_empty());
        assert_eq!(post_active_unless_front(h as usize, 0), Some(true));
        drain(&mut posted);
        assert_eq!(posted, [(WM_ACTIVATEAPP, 1), (WM_ACTIVATE, 1), (WM_SETFOCUS, 0)]);
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow(h) };
    }

    /// A window wrapped before it's shown isn't posted the focus gain then (its engine may
    /// still be setting up, pumping messages while hidden): it's posted it once, as it's
    /// shown.
    #[test]
    fn a_window_wrapped_while_hidden_is_told_it_is_active_once_shown() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, ShowWindow};
        let h = class_window();
        // A shown window's paint comes back until it's handled, so the rest is dispatched.
        let drain = |posted: &mut Vec<(u32, usize)>| {
            let mut msg: MSG = unsafe { std::mem::zeroed() };
            for _ in 0..1000 {
                if unsafe { PeekMessageW(&mut msg, h, 0, 0, PM_REMOVE) } == 0 {
                    break;
                }
                if matches!(msg.message, WM_ACTIVATEAPP | WM_ACTIVATE | WM_SETFOCUS) {
                    posted.push((msg.message, msg.wParam));
                } else {
                    unsafe { DispatchMessageW(&msg) };
                }
            }
        };
        let mut posted = Vec::new();
        drain(&mut posted);
        posted.clear();
        assert_eq!(unsafe { IsWindowVisible(h) }, 0, "made hidden");
        keep_focus(h as usize);
        // What wrapping does with the focus kept (not on in tests).
        tell_active_now_or_once_shown(h as usize);
        send_test(h);
        drain(&mut posted);
        assert!(posted.is_empty(), "nothing while it's hidden: {posted:?}");
        unsafe { ShowWindow(h, SW_SHOWNOACTIVATE) };
        send_test(h);
        drain(&mut posted);
        assert_eq!(posted, [(WM_ACTIVATEAPP, 1), (WM_ACTIVATE, 1), (WM_SETFOCUS, 0)], "once, as it's shown");
        posted.clear();
        send_test(h);
        drain(&mut posted);
        assert!(posted.is_empty(), "only once");
        assert!(!owe_active_until_shown(h as usize), "a shown window is told at once");
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow(h) };
    }

    /// The game reading its wrapped window's procedure gets its own class procedure, so a
    /// class procedure that subclasses whatever isn't itself leaves it be, and each
    /// message reaches it once.
    #[test]
    fn a_wrapped_window_shows_the_game_its_own_procedure() {
        let h = class_window();
        keep_focus(h as usize);
        assert_eq!(unsafe { real_proc(h, true) }, wrapper());
        let seen = proc_seen_by_game(h as isize, true).unwrap();
        assert_eq!(seen, class_proc as Proc as usize as isize);
        send_test(h);
        assert_eq!(CLASS_SEEN.with(|c| c.get()), 1);
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow(h) };
        assert!(!is_wrapped_for_test(h as usize));
    }

    /// A procedure the game sets on its wrapped window goes behind the wrapper, and the one
    /// it's told it replaced is the one it read: every procedure sees each message once.
    #[test]
    fn a_procedure_the_game_sets_goes_behind_the_wrapper() {
        let h = class_window();
        keep_focus(h as usize);
        let prev = proc_set_by_game(h as isize, true, sub_proc as Proc as usize as isize).unwrap();
        assert_eq!(prev, class_proc as Proc as usize as isize);
        SUB_PREV.with(|c| c.set(prev));
        assert_eq!(unsafe { real_proc(h, true) }, wrapper(), "the wrapper stays in front");
        assert_eq!(proc_seen_by_game(h as isize, true), Some(sub_proc as Proc as usize as isize));
        send_test(h);
        assert_eq!((SUB_SEEN.with(|c| c.get()), CLASS_SEEN.with(|c| c.get())), (1, 1));
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow(h) };
    }

    /// A class procedure that took the wrapper as its previous one past the hooks hands
    /// every message back to it: the wrapper answers with Windows' default instead of
    /// going round until the stack runs out.
    #[test]
    fn a_procedure_handing_messages_back_to_the_wrapper_does_not_loop() {
        use windows_sys::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW;
        let h = class_window();
        keep_focus(h as usize);
        // What a class procedure that subclasses finds and does, with no hooks in this
        // test process.
        let found = unsafe { real_proc(h, true) };
        assert_eq!(found, wrapper());
        CLASS_PREV.with(|c| c.set(found));
        unsafe { SetWindowLongPtrW(h, GWLP_WNDPROC, class_proc as Proc as usize as _) };
        send_test(h);
        assert_eq!(CLASS_SEEN.with(|c| c.get()), 2, "once from Windows, once from the wrapper");
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow(h) };
    }

    /// Reading or setting a wrapped window's procedure through the other character set's
    /// calls lets Windows handle its conversion handle while keeping the focus wrapper in
    /// the chain (so DirectInput reading `GWLP_WNDPROC` via W on an ANSI window doesn't
    /// strip focus suppression).
    #[test]
    fn the_other_character_set_keeps_the_wrapper_in_place() {
        let h = class_window();
        keep_focus(h as usize);
        assert_eq!(proc_seen_by_game(h as isize, false), None);
        assert!(is_wrapped_for_test(h as usize));
        assert_eq!(unsafe { real_proc(h, true) }, wrapper());
        send_test(h);
        assert_eq!(CLASS_SEEN.with(|c| c.get()), 1);
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow(h) };
        assert!(!is_wrapped_for_test(h as usize));
    }

    #[test]
    fn raw_input_devices_get_inputsink() {
        let mut kb = RawInputDevice { usage_page: 1, usage: 6, flags: 0, hwnd_target: 0x100 };
        assert!(upgrade_raw_input_device(&mut kb, 0x200));
        assert_eq!(kb.flags, RIDEV_INPUTSINK);
        assert_eq!(kb.hwnd_target, 0x100);
        // Null target adopts fallback HWND so RIDEV_INPUTSINK is valid.
        let mut ms = RawInputDevice { usage_page: 1, usage: 2, flags: 0, hwnd_target: 0 };
        assert!(upgrade_raw_input_device(&mut ms, 0x200));
        assert_eq!((ms.flags, ms.hwnd_target), (RIDEV_INPUTSINK, 0x200));
        // Controllers too: a background pane's copy reads its own.
        for usage in [4, 5, 8] {
            let mut pad = RawInputDevice { usage_page: 1, usage, flags: 0, hwnd_target: 0x100 };
            assert!(upgrade_raw_input_device(&mut pad, 0x200), "usage {usage}");
            assert_eq!(pad.flags, RIDEV_INPUTSINK);
        }
        // INPUTSINK can't go beside CAPTUREMOUSE or EXINPUTSINK: those go.
        let mut cap = RawInputDevice { usage_page: 1, usage: 2, flags: RIDEV_CAPTUREMOUSE | 0x30, hwnd_target: 0x100 };
        assert!(upgrade_raw_input_device(&mut cap, 0x200));
        assert_eq!(cap.flags, RIDEV_INPUTSINK | 0x30);
        let mut ex = RawInputDevice { usage_page: 1, usage: 6, flags: RIDEV_EXINPUTSINK, hwnd_target: 0x100 };
        assert!(upgrade_raw_input_device(&mut ex, 0x200));
        assert_eq!(ex.flags, RIDEV_INPUTSINK);
        // Removals and other devices are left alone.
        let mut rem = RawInputDevice { usage_page: 1, usage: 6, flags: RIDEV_REMOVE, hwnd_target: 0 };
        assert!(!upgrade_raw_input_device(&mut rem, 0x200));
        let mut consumer = RawInputDevice { usage_page: 0x0C, usage: 1, flags: 0, hwnd_target: 0x100 };
        assert!(!upgrade_raw_input_device(&mut consumer, 0x200));
    }

    #[test]
    fn forwarded_key_mark_is_stripped_for_game_wndproc() {
        let base = 0x001E_0001_isize;
        let marked = base | peerparty_protocol::session::FORWARDED_KEY;
        assert_eq!(clean_forwarded_key_lparam(WM_KEYDOWN, marked, true), base);
        assert_eq!(clean_forwarded_key_lparam(WM_KEYUP, marked, true), base);
        assert_eq!(clean_forwarded_key_lparam(WM_SYSKEYDOWN, marked, true), base);
        assert_eq!(clean_forwarded_key_lparam(WM_SYSKEYUP, marked, true), base);
        // Untouched when not spoofing or on non-key messages (e.g. WM_CHAR).
        assert_eq!(clean_forwarded_key_lparam(WM_KEYDOWN, marked, false), marked);
        assert_eq!(clean_forwarded_key_lparam(0x0102, marked, true), marked);
    }

    #[test]
    fn wm_input_inputsink_is_rewritten_to_foreground_when_spoofing() {
        assert_eq!(spoof_raw_input_wparam(WM_INPUT, RIM_INPUTSINK, true), RIM_INPUT);
        assert_eq!(spoof_raw_input_wparam(WM_INPUT, RIM_INPUT, true), RIM_INPUT);
        assert_eq!(spoof_raw_input_wparam(WM_INPUT, 0x0300 | RIM_INPUTSINK, true), 0x0300 | RIM_INPUT);
        assert_eq!(spoof_raw_input_wparam(WM_INPUT, RIM_INPUTSINK, false), RIM_INPUTSINK);
        assert_eq!(spoof_raw_input_wparam(WM_KEYDOWN, RIM_INPUTSINK, true), RIM_INPUTSINK);
    }

    #[test]
    fn dev_broadcast_interface_delivers_nonempty_paths_to_ansi_and_unicode_windows() {
        use std::cell::RefCell;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExA, CreateWindowExW, DefWindowProcA, DefWindowProcW, DestroyWindow,
            DispatchMessageW, GetMessageW, MSG, PostMessageW, RegisterClassA, RegisterClassW,
            WNDCLASSA, WNDCLASSW,
        };
        const WM_QUIT_TEST: u32 = 0x8001;
        thread_local! {
            static GOT: RefCell<Vec<(bool, usize, u32, [u8; 16], Vec<u8>)>> = const { RefCell::new(Vec::new()) };
        }
        unsafe fn record(unicode: bool, w: usize, l: isize) {
            let mut guid = [0u8; 16];
            let mut dtype = 0u32;
            let mut name = Vec::new();
            if l != 0 {
                let p = l as *const u8;
                let size = u32::from_le_bytes(unsafe { *(p as *const [u8; 4]) }) as usize;
                dtype = u32::from_le_bytes(unsafe { *(p.add(4) as *const [u8; 4]) });
                guid = unsafe { *(p.add(12) as *const [u8; 16]) };
                if size > 28 {
                    name = unsafe { std::slice::from_raw_parts(p.add(28), size - 28) }.to_vec();
                }
            }
            GOT.with(|g| g.borrow_mut().push((unicode, w, dtype, guid, name)));
        }
        unsafe extern "system" fn proc_a(h: HWND, m: u32, w: usize, l: isize) -> isize {
            if m == WM_DEVICECHANGE {
                unsafe { record(false, w, l) };
                return 1;
            }
            unsafe { DefWindowProcA(h, m, w, l) }
        }
        unsafe extern "system" fn proc_w(h: HWND, m: u32, w: usize, l: isize) -> isize {
            if m == WM_DEVICECHANGE {
                unsafe { record(true, w, l) };
                return 1;
            }
            unsafe { DefWindowProcW(h, m, w, l) }
        }

        let (synth_buf, is_real) = build_dev_broadcast_w(None);
        assert!(!is_real);
        let custom_str = r"\\?\HID#VID_045E&PID_028E&IG_00#7&1234&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}";
        let custom_u16: Vec<u16> = custom_str.encode_utf16().chain(Some(0)).collect();
        let (real_buf, is_real) = build_dev_broadcast_w(Some(&custom_u16));
        assert!(is_real);

        let cls_a = b"PeerPartyDevChgTestA\0";
        let cls_w: Vec<u16> = "PeerPartyDevChgTestW\0".encode_utf16().collect();
        let mut wca: WNDCLASSA = unsafe { std::mem::zeroed() };
        wca.lpfnWndProc = Some(proc_a);
        wca.lpszClassName = cls_a.as_ptr();
        unsafe { RegisterClassA(&wca) };
        let mut wcw: WNDCLASSW = unsafe { std::mem::zeroed() };
        wcw.lpfnWndProc = Some(proc_w);
        wcw.lpszClassName = cls_w.as_ptr();
        unsafe { RegisterClassW(&wcw) };
        let ha = unsafe { CreateWindowExA(0, cls_a.as_ptr(), b"\0".as_ptr(), 0, 0, 0, 0, 0, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null()) };
        let hw = unsafe { CreateWindowExW(0, cls_w.as_ptr(), [0u16].as_ptr(), 0, 0, 0, 0, 0, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null()) };
        assert!(!ha.is_null() && !hw.is_null());

        GOT.with(|g| g.borrow_mut().clear());
        let ha_raw = ha as usize;
        let hw_raw = hw as usize;
        let job = DeviceNotifyJob {
            hwnds: vec![ha_raw, hw_raw],
            message_only: 0,
            arrival: Some((real_buf, true)),
            removal: Some((synth_buf, false)),
            raw_notify_hwnds: Vec::new(),
            arrival_raw_handle: None,
            removal_raw_handle: None,
        };
        let sender = std::thread::spawn(move || {
            let res = deliver_device_change(&job);
            unsafe { PostMessageW(hw_raw as HWND, WM_QUIT_TEST, 0, 0) };
            res
        });
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        while unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) } > 0 {
            if msg.message == WM_QUIT_TEST {
                break;
            }
            unsafe { DispatchMessageW(&msg) };
        }
        let (delivered, failed, last_err) = sender.join().unwrap();
        assert_eq!((delivered, failed, last_err), (2, 0, 0));

        GOT.with(|g| {
            let events = g.borrow();
            // Both ANSI and Unicode windows must receive DEVNODES_CHANGED, REMOVECOMPLETE, and ARRIVAL.
            for unicode in [false, true] {
                assert!(events.iter().any(|e| e.0 == unicode && e.1 == DBT_DEVNODES_CHANGED));
                let rem = events.iter().find(|e| e.0 == unicode && e.1 == DBT_DEVICEREMOVECOMPLETE).expect("DBT_DEVICEREMOVECOMPLETE delivered");
                assert_eq!((rem.2, rem.3), (DBT_DEVTYP_DEVICEINTERFACE, GUID_DEVINTERFACE_HID));
                let arr = events.iter().find(|e| e.0 == unicode && e.1 == DBT_DEVICEARRIVAL).expect("DBT_DEVICEARRIVAL delivered");
                assert_eq!((arr.2, arr.3), (DBT_DEVTYP_DEVICEINTERFACE, GUID_DEVINTERFACE_HID));
                if unicode {
                    let units: Vec<u16> = arr.4.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                    let n = units.iter().position(|&c| c == 0).expect("wide NUL");
                    assert_eq!(String::from_utf16(&units[..n]).unwrap(), custom_str);
                } else {
                    let n = arr.4.iter().position(|&b| b == 0).expect("ANSI NUL");
                    assert_eq!(std::str::from_utf8(&arr.4[..n]).unwrap(), custom_str);
                    // Non-empty even if an ANSI window reads dbcc_name as 16-bit code units.
                    assert_ne!(u16::from_le_bytes([arr.4[0], arr.4[1]]), 0);
                }
            }
        });
        unsafe {
            DestroyWindow(ha);
            DestroyWindow(hw);
        }
    }

    #[test]
    fn kept_window_pos_zorder_shows_atomically_behind_live_compositor() {
        let pane = PaneRect { x: 0, y: 0, width: 1720, height: 1440 };
        let (_, _, _, _, nflags) = kept_window_pos(pane, 0, 0, 1720, 1440, SWP_SHOWWINDOW_FLAG);
        assert_ne!(nflags & SWP_NOZORDER_FLAG, 0);

        // With SWP_SHOWWINDOW and a live compositor, place atomically behind `comp`.
        let (after, flags) = kept_window_pos_zorder(0x100, nflags, 0x999);
        assert_eq!(after, 0x999);
        assert_eq!(flags & SWP_NOZORDER_FLAG, 0);
        assert_ne!(flags & SWP_SHOWWINDOW_FLAG, 0);
        assert_ne!(flags & SWP_NOACTIVATE_FLAG, 0);
        assert_ne!(flags & SWP_NOSENDCHANGING_FLAG, 0);

        // Without a live compositor (or when h == comp), preserve existing behavior.
        assert_eq!(kept_window_pos_zorder(0x100, nflags, 0), (0, nflags));
        assert_eq!(kept_window_pos_zorder(0x999, nflags, 0x999), (0, nflags));

        // Without SWP_SHOWWINDOW, preserve SWP_NOZORDER and after = 0.
        let (_, _, _, _, move_flags) = kept_window_pos(pane, 0, 0, 1720, 1440, 0);
        assert_eq!(kept_window_pos_zorder(0x100, move_flags, 0x999), (0, move_flags));
    }

    #[test]
    fn helper_windows_sink_behind_compositor_without_sinking_dialogs_or_children() {
        assert!(should_sink_helper_window(false, false, WS_POPUP | WS_VISIBLE, true, true));
        assert!(!should_sink_helper_window(false, true, WS_POPUP | WS_VISIBLE, true, true), "dialogs stay over their pane");
        assert!(!should_sink_helper_window(false, false, WS_CHILD | WS_VISIBLE, true, true), "child windows are never sunk");
        assert!(!should_sink_helper_window(true, false, WS_POPUP | WS_VISIBLE, true, true), "contained windows use contained path");
        assert!(!should_sink_helper_window(false, false, WS_POPUP | WS_VISIBLE, false, true));
        assert!(!should_sink_helper_window(false, false, WS_POPUP | WS_VISIBLE, true, false));

        // Showing a helper window via SetWindowPos sinks it behind `comp`.
        let (after, flags) = helper_window_pos_zorder(0x200, 0, SWP_NOZORDER_FLAG | SWP_SHOWWINDOW_FLAG, 0x999);
        assert_eq!(after, 0x999);
        assert_eq!(flags & SWP_NOZORDER_FLAG, 0);
        assert_ne!(flags & SWP_NOACTIVATE_FLAG, 0);
        assert_ne!(flags & SWP_NOSENDCHANGING_FLAG, 0);

        // Raising a helper window (after = HWND_TOP, no SWP_NOZORDER) also sinks behind `comp`.
        let (after2, flags2) = helper_window_pos_zorder(0x200, 0, SWP_NOMOVE | SWP_NOSIZE, 0x999);
        assert_eq!(after2, 0x999);
        assert_eq!(flags2 & SWP_NOZORDER_FLAG, 0);

        // Moving without showing or changing z-order (or hiding) is left untouched.
        assert_eq!(helper_window_pos_zorder(0x200, 0, SWP_NOZORDER_FLAG, 0x999), (0, SWP_NOZORDER_FLAG));
        assert_eq!(helper_window_pos_zorder(0x200, 0, SWP_HIDEWINDOW_FLAG, 0x999), (0, SWP_HIDEWINDOW_FLAG));
        assert_eq!(helper_window_pos_zorder(0x200, -2, SWP_NOMOVE, 0x999), (-2, SWP_NOMOVE));
        assert_eq!(helper_window_pos_zorder(0x200, 0, SWP_SHOWWINDOW_FLAG, 0), (0, SWP_SHOWWINDOW_FLAG));
    }
}
