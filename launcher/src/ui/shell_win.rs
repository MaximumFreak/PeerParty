//! Native Win32 + Direct3D 11 Unified GPU Shell for PeerParty on Windows.
//!
//! Renders PeerParty's unified `App` directly through `host::gpu::Gpu` + `gpu_egui::D3d11Egui`
//! (System32 D3D11/DXGI/D3DCompiler — zero OpenGL/WGL/eframe windowing overhead, native SDR
//! and HDR scRGB support, 0% idle GPU/CPU usage). Split-screen launches run in-process with
//! immediate cover-art RAM eviction (`ctx.forget_all_images()`) and seamless return to the
//! Library when the session ends.

#![cfg(windows)]

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, CursorIcon, Key, Modifiers, OutputCommand, PointerButton, Pos2, Rect, pos2, vec2};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{ScreenToClient, ValidateRect};
use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetCapture, GetKeyState, ReleaseCapture, VK_CONTROL, VK_MENU, VK_SHIFT};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::host::compositor::win::{COMPOSITOR_STYLE, WindowData};
use crate::host::gpu::Gpu;
use crate::host::gpu_egui::EguiLayer;
use crate::platform;
use crate::t;
use crate::ui::store::{Settings, WindowPlace};
use crate::ui::{App, covers, theme};

pub(crate) const WM_APP_REPAINT: u32 = WM_APP + 101;
pub(crate) const WM_APP_MORPH_TO_SESSION: u32 = WM_APP + 102;
pub(crate) const WM_APP_RESTORE_TO_LAUNCHER: u32 = WM_APP + 103;
pub(crate) const WM_APP_UPDATE_CURSOR: u32 = WM_APP + 104;

const MODE_LAUNCHER: u8 = 0;
const MODE_SESSION: u8 = 1;
const CF_UNICODETEXT: u32 = 13;
const WM_MOUSELEAVE: u32 = 0x02A3;
const MIN_W: i32 = 900;
const MIN_H: i32 = 560;

/// Parameters passed synchronously via `SendMessageW(WM_APP_MORPH_TO_SESSION)` from
/// `HostWindow::attach_persistent` on the session thread to `shell_win`'s owning thread.
pub(crate) struct MorphParams {
    pub bounds: crate::host::MonitorBounds,
    pub title: Vec<u16>,
    pub icon_big: HICON,
    pub icon_small: HICON,
    pub wdata: *mut WindowData,
    pub hidden: bool,
    pub out_gpu: Option<Gpu>,
    pub accepted: bool,
}

/// Parameters passed synchronously via `SendMessageW(WM_APP_RESTORE_TO_LAUNCHER)` from
/// `HostWindow::drop` to return the live `Gpu` and restore the persistent window.
pub(crate) struct RestoreParams {
    pub gpu: Option<Gpu>,
    pub keep_fullscreen: bool,
    /// When true, `restore_to_launcher` switches back to `MODE_LAUNCHER` and returns `Gpu`
    /// while deferring the style/placement restore until `shell_win::run` has painted the
    /// first Library frame (eliminating black flashes and allowing a smooth ease-out glide).
    pub defer_geometry: bool,
}

struct ShellState {
    events: Mutex<VecDeque<egui::Event>>,
    resized: AtomicBool,
    repaint: AtomicBool,
    focused: AtomicBool,
    close_requested: AtomicBool,
    cursor: Mutex<CursorIcon>,
    dpi: std::sync::atomic::AtomicU32,
    /// Non-zero IEEE-754 bits of `launching_ppp` while `draw_launching_shell` is active so
    /// Win32 pointer coordinates match `egui`'s scaled coordinate space.
    launching_ppp_bits: std::sync::atomic::AtomicU32,
    surrogate: Mutex<Option<u16>>,
    mode: AtomicU8,
    session_wdata: AtomicPtr<WindowData>,
    gpu: Mutex<Option<Gpu>>,
    saved_wp: Mutex<Option<WINDOWPLACEMENT>>,
    saved_screen_rect: Mutex<Option<RECT>>,
    couch: AtomicBool,
    fullscreen_morphed: AtomicBool,
    underlay_evicted: AtomicBool,
    restoring_placement: AtomicBool,
    session_restored: AtomicBool,
    pointer_in_client: AtomicBool,
    drag_rect_px: Mutex<Option<RECT>>,
    peerparty_icons: Mutex<(usize, usize)>,
    game_icons: Mutex<(usize, usize)>,
}

impl Default for ShellState {
    fn default() -> ShellState {
        ShellState {
            events: Mutex::new(VecDeque::new()),
            resized: AtomicBool::new(true),
            repaint: AtomicBool::new(true),
            focused: AtomicBool::new(true),
            close_requested: AtomicBool::new(false),
            cursor: Mutex::new(CursorIcon::Default),
            dpi: std::sync::atomic::AtomicU32::new(96),
            launching_ppp_bits: std::sync::atomic::AtomicU32::new(0),
            surrogate: Mutex::new(None),
            mode: AtomicU8::new(MODE_LAUNCHER),
            session_wdata: AtomicPtr::new(std::ptr::null_mut()),
            gpu: Mutex::new(None),
            saved_wp: Mutex::new(None),
            saved_screen_rect: Mutex::new(None),
            couch: AtomicBool::new(false),
            fullscreen_morphed: AtomicBool::new(false),
            underlay_evicted: AtomicBool::new(false),
            restoring_placement: AtomicBool::new(false),
            session_restored: AtomicBool::new(false),
            pointer_in_client: AtomicBool::new(false),
            drag_rect_px: Mutex::new(None),
            peerparty_icons: Mutex::new((0, 0)),
            game_icons: Mutex::new((0, 0)),
        }
    }
}

fn rect_to_px(r: Rect, ppp: f32) -> RECT {
    RECT {
        left: (r.min.x * ppp).round() as i32,
        top: (r.min.y * ppp).round() as i32,
        right: (r.max.x * ppp).round() as i32,
        bottom: (r.max.y * ppp).round() as i32,
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn current_modifiers() -> Modifiers {
    let down = |vk: u16| unsafe { GetKeyState(i32::from(vk)) } < 0;
    let ctrl = down(VK_CONTROL);
    Modifiers { alt: down(VK_MENU), ctrl, shift: down(VK_SHIFT), mac_cmd: false, command: ctrl }
}

fn client_size(hwnd: HWND) -> (u32, u32) {
    let mut r: RECT = unsafe { std::mem::zeroed() };
    if unsafe { GetClientRect(hwnd, &mut r) } == 0 {
        return (1280, 800);
    }
    ((r.right - r.left).max(1) as u32, (r.bottom - r.top).max(1) as u32)
}

fn window_place(hwnd: HWND) -> Option<WindowPlace> {
    if unsafe { IsIconic(hwnd) } != 0 {
        return None;
    }
    let maximized = unsafe { IsZoomed(hwnd) } != 0;
    let mut wp: WINDOWPLACEMENT = unsafe { std::mem::zeroed() };
    wp.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
    if unsafe { GetWindowPlacement(hwnd, &mut wp) } == 0 {
        return None;
    }
    let r = wp.rcNormalPosition;
    let dpi_u32 = unsafe { GetDpiForWindow(hwnd) }.max(96);
    let scale = dpi_u32 as f32 / 96.0;
    // Clamp in logical points AFTER dividing by DPI scale so high-DPI monitors never
    // shrink saved dimensions below MIN_W x MIN_H logical points.
    let w = ((r.right - r.left) as f32 / scale).max(MIN_W as f32);
    let h = ((r.bottom - r.top) as f32 / scale).max(MIN_H as f32);
    Some(WindowPlace { x: r.left as f32 / scale, y: r.top as f32 / scale, w, h, maximized, dpi: Some(dpi_u32) })
}

fn make_egui_context(hwnd: HWND) -> egui::Context {
    let ctx = egui::Context::default();
    covers::install(&ctx);
    theme::install_fonts(&ctx);
    theme::apply(&ctx);
    let hwnd_raw = hwnd as usize;
    ctx.set_request_repaint_callback(move |info| {
        if info.delay.is_zero() {
            unsafe { PostMessageW(hwnd_raw as HWND, WM_APP_REPAINT, 0, 0) };
            return;
        }
        // A delayed request (a page that refreshes every few seconds) waits for its time:
        // drawn at once, the page would ask again in that frame and the window never rests.
        if info.delay >= Duration::from_secs(3600) {
            return;
        }
        let at = Instant::now() + info.delay;
        let mut d = DELAYED_REPAINT.lock().unwrap_or_else(|e| e.into_inner());
        if d.is_none_or(|t| at < t) {
            *d = Some(at);
        }
        drop(d);
        // Wakes the loop so it takes the new time into account.
        unsafe { PostMessageW(hwnd_raw as HWND, WM_NULL, 0, 0) };
    });
    ctx
}

/// The soonest delayed repaint egui asked for from outside a frame (`make_egui_context`).
static DELAYED_REPAINT: Mutex<Option<Instant>> = Mutex::new(None);

/// Computes initial physical window `(style, x, y, w, h, maximize)` from saved logical
/// `WindowPlace` across all connected monitors (matching each monitor's own DPI so mixed-DPI
/// multi-monitor positions restore without shifting or snapping back to Monitor 0).
fn compute_initial_window_on(
    couch: bool,
    saved: Option<WindowPlace>,
    monitors: &[crate::host::MonitorBounds],
    mon: crate::host::MonitorBounds,
    sys_scale: f32,
) -> (u32, i32, i32, i32, i32, bool) {
    let mon_scale = (mon.dpi.max(96) as f32) / 96.0;
    let fallback_scale = sys_scale.max(mon_scale).max(1.0);
    if couch {
        return (WS_POPUP | WS_CLIPCHILDREN, mon.x, mon.y, mon.width as i32, mon.height as i32, false);
    }
    let default_w = ((1280.0 * mon_scale).round() as i32).min((mon.width as i32 - 40).max(MIN_W));
    let default_h = ((800.0 * mon_scale).round() as i32).min((mon.height as i32 - 60).max(MIN_H));
    if let Some(wp) = saved {
        // Saved dimensions are logical points (`window_place` divides by `GetDpiForWindow`).
        // Guard against legacy tiny values (e.g. saved before DPI scaling was applied).
        let logical_w = if wp.w < MIN_W as f32 { 1280.0 } else { wp.w };
        let logical_h = if wp.h < MIN_H as f32 { 800.0 } else { wp.h };
        let point_on_any = |cx: i32, cy: i32| {
            monitors.iter().any(|m| {
                cx >= m.x
                    && cx < m.x.saturating_add(m.width as i32)
                    && cy >= m.y
                    && cy < m.y.saturating_add(m.height as i32)
            })
        };
        // When `wp.dpi` was recorded by `window_place()`, reconstruct exact physical
        // coordinates with that DPI first (eliminating mixed-DPI false matches).
        if let Some(saved_dpi) = wp.dpi {
            let s = (saved_dpi.max(96) as f32) / 96.0;
            let phys_w = (logical_w * s).round().max(MIN_W as f32 * s) as i32;
            let phys_h = (logical_h * s).round().max(MIN_H as f32 * s) as i32;
            let phys_x = (wp.x * s).round() as i32;
            let phys_y = (wp.y * s).round() as i32;
            let cx = phys_x.saturating_add(phys_w / 2);
            let cy = phys_y.saturating_add((12.0 * s).round() as i32);
            if point_on_any(cx, cy) || platform::physical_on_screen(cx, cy) {
                return (WS_OVERLAPPEDWINDOW, phys_x, phys_y, phys_w, phys_h, wp.maximized);
            }
        }
        // Legacy fallback (no saved DPI): match against each connected monitor using its own DPI.
        for m in monitors {
            let m_scale = (m.dpi.max(96) as f32) / 96.0;
            let phys_w = (logical_w * m_scale).round().max(MIN_W as f32 * m_scale) as i32;
            let phys_h = (logical_h * m_scale).round().max(MIN_H as f32 * m_scale) as i32;
            let phys_x = (wp.x * m_scale).round() as i32;
            let phys_y = (wp.y * m_scale).round() as i32;
            let cx = phys_x.saturating_add(phys_w / 2);
            let cy = phys_y.saturating_add((12.0 * m_scale).round() as i32);
            if cx >= m.x
                && cx < m.x.saturating_add(m.width as i32)
                && cy >= m.y
                && cy < m.y.saturating_add(m.height as i32)
            {
                return (WS_OVERLAPPEDWINDOW, phys_x, phys_y, phys_w, phys_h, wp.maximized);
            }
        }
        let phys_w = (logical_w * fallback_scale).round().max(MIN_W as f32 * fallback_scale) as i32;
        let phys_h = (logical_h * fallback_scale).round().max(MIN_H as f32 * fallback_scale) as i32;
        let phys_x = (wp.x * fallback_scale).round() as i32;
        let phys_y = (wp.y * fallback_scale).round() as i32;
        let on = platform::physical_on_screen(phys_x + phys_w / 2, phys_y + (12.0 * fallback_scale).round() as i32);
        let (x, y) = if on {
            (phys_x, phys_y)
        } else {
            (mon.x + (mon.width as i32 - phys_w) / 2, mon.y + (mon.height as i32 - phys_h) / 2)
        };
        (WS_OVERLAPPEDWINDOW, x, y, phys_w, phys_h, wp.maximized)
    } else {
        let wx = mon.x + (mon.width as i32 - default_w) / 2;
        let wy = mon.y + (mon.height as i32 - default_h) / 2;
        // Default to maximized for new users so the custom title bar aligns seamlessly
        // with borderless fullscreen gameplay (0px shift).
        (WS_OVERLAPPEDWINDOW, wx, wy, default_w, default_h, true)
    }
}

#[cfg(test)]
fn compute_initial_window(couch: bool, saved: Option<WindowPlace>, mon: crate::host::MonitorBounds, sys_scale: f32) -> (u32, i32, i32, i32, i32, bool) {
    compute_initial_window_on(couch, saved, &[mon], mon, sys_scale)
}

type DwmSetAttrFn = unsafe extern "system" fn(HWND, u32, *const i32, u32) -> i32;

fn dwm_set_window_attribute() -> Option<DwmSetAttrFn> {
    static FN: std::sync::OnceLock<Option<DwmSetAttrFn>> = std::sync::OnceLock::new();
    *FN.get_or_init(|| {
        let dll = wide("dwmapi.dll");
        let h = unsafe { LoadLibraryExW(dll.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if h.is_null() {
            return None;
        }
        unsafe { GetProcAddress(h, c"DwmSetWindowAttribute".as_ptr().cast()) }.map(|p| unsafe { std::mem::transmute(p) })
    })
}

fn set_dark_titlebar(hwnd: HWND) {
    if let Some(f) = dwm_set_window_attribute() {
        let dark = 1i32;
        // DWMWA_USE_IMMERSIVE_DARK_MODE (20 on Win10 2004+/Win11, 19 on older Win10).
        unsafe {
            let _ = f(hwnd, 20, &dark, 4);
            let _ = f(hwnd, 19, &dark, 4);
        }
    }
}

/// Extends the DWM frame by `top` pixels into the top of the client area (`1` so our
/// custom-chrome borderless `WS_OVERLAPPEDWINDOW` keeps Windows' native drop shadow and
/// crisp edges; `0` in fullscreen `WS_POPUP` session mode to preserve DirectFlip/MPO).
fn extend_frame_for_shadow(hwnd: HWND, top: i32) {
    #[repr(C)]
    struct DwmMargins {
        left: i32,
        right: i32,
        top: i32,
        bottom: i32,
    }
    type ExtendFn = unsafe extern "system" fn(HWND, *const DwmMargins) -> i32;
    static FN: std::sync::OnceLock<Option<ExtendFn>> = std::sync::OnceLock::new();
    let f = *FN.get_or_init(|| {
        let dll = wide("dwmapi.dll");
        let h = unsafe { LoadLibraryExW(dll.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if h.is_null() {
            return None;
        }
        unsafe { GetProcAddress(h, c"DwmExtendFrameIntoClientArea".as_ptr().cast()) }.map(|p| unsafe { std::mem::transmute(p) })
    });
    if let Some(f) = f {
        let m = DwmMargins { left: 0, right: 0, top, bottom: 0 };
        unsafe {
            let _ = f(hwnd, &m);
        }
    }
}

/// Sets Windows 11 `DWMWA_WINDOW_CORNER_PREFERENCE` (`1` = `DWMWCP_DONOTROUND` for
/// borderless DirectFlip/MPO promotion, `0` = `DWMWCP_DEFAULT` when restored).
fn set_window_corner_preference(hwnd: HWND, pref: i32) {
    if let Some(f) = dwm_set_window_attribute() {
        unsafe {
            let _ = f(hwnd, 33, &pref, 4);
        }
    }
}

/// Enables or disables DWM window transition animations (`DWMWA_TRANSITIONS_FORCEDISABLED`)
/// so restoring desktop chrome does not play a jarring bounce animation.
fn set_dwm_transitions_disabled(hwnd: HWND, disabled: bool) {
    if let Some(f) = dwm_set_window_attribute() {
        let val = i32::from(disabled);
        unsafe {
            let _ = f(hwnd, 3, &val, 4);
        }
    }
}

/// Waits for DWM to complete the current composition pass so the newly presented frame is
/// visible before re-enabling DWM transition animations.
fn dwm_flush() {
    type FlushFn = unsafe extern "system" fn() -> i32;
    static FN: std::sync::OnceLock<Option<FlushFn>> = std::sync::OnceLock::new();
    let f = *FN.get_or_init(|| {
        let dll = wide("dwmapi.dll");
        let h = unsafe { LoadLibraryExW(dll.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if h.is_null() {
            return None;
        }
        unsafe { GetProcAddress(h, c"DwmFlush".as_ptr().cast()) }.map(|p| unsafe { std::mem::transmute(p) })
    });
    if let Some(f) = f {
        unsafe {
            let _ = f();
        }
    }
}

static LAUNCH_T0: Mutex<Option<Instant>> = Mutex::new(None);

/// Marks `t+0ms` for split-screen launch transition diagnostics in `peerparty-shell-*.log`.
fn mark_launch_start() {
    *LAUNCH_T0.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
}

/// Milliseconds elapsed since the active split-screen launch started (0 if none).
pub(crate) fn launch_elapsed_ms() -> u128 {
    LAUNCH_T0
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .map_or(0, |t| t.elapsed().as_millis())
}

/// Flushes DWM and re-enables DWM transition animations once the first fullscreen
/// `ShellUi` frame has presented after `morph_to_session`.
pub(crate) fn finish_session_morph_transition(hwnd: HWND) {
    if hwnd.is_null() {
        return;
    }
    dwm_flush();
    set_dwm_transitions_disabled(hwnd, false);
}

fn launching_ppp(dpi: u32, overlay_scale: f32) -> f32 {
    ((dpi.max(96) as f32 / 96.0).clamp(0.75, 3.0) * overlay_scale.clamp(0.75, 1.5)).clamp(0.75, 3.0)
}

fn target_monitor_from_args(args: &[String]) -> crate::host::MonitorBounds {
    let mon_num = args
        .windows(2)
        .find(|w| w[0] == "--monitor")
        .and_then(|w| w[1].parse::<u32>().ok())
        .or_else(|| args.iter().find_map(|a| a.strip_prefix("--monitor=").and_then(|v| v.parse::<u32>().ok())));
    crate::host::initial_session_bounds(mon_num)
}

/// Saves the windowed/maximized placement only on the first morph so split->split
/// switches or early launch morphs never overwrite the user's normal desktop position.
fn save_window_placement_if_needed(hwnd: HWND, st: &ShellState) {
    if st.couch.load(Ordering::Relaxed) {
        return;
    }
    let mut wp_guard = st.saved_wp.lock().unwrap_or_else(|e| e.into_inner());
    if wp_guard.is_none() {
        let mut wp: WINDOWPLACEMENT = unsafe { std::mem::zeroed() };
        wp.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
        if unsafe { GetWindowPlacement(hwnd, &mut wp) } != 0 {
            *wp_guard = Some(wp);
        }
        if unsafe { IsZoomed(hwnd) == 0 && IsIconic(hwnd) == 0 } {
            let mut wr: RECT = unsafe { std::mem::zeroed() };
            if unsafe { GetWindowRect(hwnd, &mut wr) } != 0 {
                *st.saved_screen_rect.lock().unwrap_or_else(|e| e.into_inner()) = Some(wr);
            }
        } else {
            *st.saved_screen_rect.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
    }
}

fn already_at_fullscreen_bounds(hwnd: HWND, st: &ShellState, b: crate::host::MonitorBounds) -> bool {
    if !st.couch.load(Ordering::Relaxed) && !st.fullscreen_morphed.load(Ordering::Acquire) {
        return false;
    }
    if unsafe { IsIconic(hwnd) != 0 || IsWindowVisible(hwnd) == 0 } {
        return false;
    }
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32;
    if style & WS_CAPTION != 0 {
        return false;
    }
    let mut wr: RECT = unsafe { std::mem::zeroed() };
    if unsafe { GetWindowRect(hwnd, &mut wr) } == 0 {
        return false;
    }
    let (w, h) = (i32::try_from(b.width).unwrap_or(i32::MAX), i32::try_from(b.height).unwrap_or(i32::MAX));
    wr.left == b.x && wr.top == b.y && (wr.right - wr.left) == w && (wr.bottom - wr.top) == h
}

/// Morphs the single persistent `hwnd` in-place from windowed/maximized Launcher mode to
/// borderless fullscreen Session mode (zero non-client border, game title/icon, live `Gpu`
/// handoff). Runs synchronously on `hwnd`'s owning thread via `WM_APP_MORPH_TO_SESSION`.
unsafe fn morph_to_session(hwnd: HWND, st: &ShellState, params: &mut MorphParams) {
    unsafe {
        if GetCapture() == hwnd {
            ReleaseCapture();
        }
    }
    st.events.lock().unwrap_or_else(|e| e.into_inner()).clear();
    *st.surrogate.lock().unwrap_or_else(|e| e.into_inner()) = None;

    save_window_placement_if_needed(hwnd, st);

    let b = params.bounds;
    let already_fullscreen = !params.hidden && already_at_fullscreen_bounds(hwnd, st, b);

    // Freeze the last presented Launching frame on DWM and keep DirectComposition active
    // across any SetWindowPos + set_sync_interval until `open_shell_launching` presents the
    // first fullscreen ShellUi frame atomically.
    if let Some(g) = st.gpu.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        g.set_hold_frame(true);
        g.set_transparency(true);
    }

    if !already_fullscreen {
        if unsafe { IsIconic(hwnd) } != 0 {
            unsafe { ShowWindow(hwnd, SW_RESTORE) };
        }
        set_dwm_transitions_disabled(hwnd, true);
        set_window_corner_preference(hwnd, 1); // DWMWCP_DONOTROUND
        let style = if params.hidden { COMPOSITOR_STYLE & !WS_VISIBLE } else { COMPOSITOR_STYLE };
        unsafe {
            SetWindowLongPtrW(hwnd, GWL_STYLE, style as isize);
        }
    }
    unsafe {
        if !params.title.is_empty() {
            SetWindowTextW(hwnd, params.title.as_ptr());
        }
    }

    // Apply game icons (falling back to PeerParty's own icons) and destroy any prior game icons.
    let (pp_big, pp_small) = *st.peerparty_icons.lock().unwrap_or_else(|e| e.into_inner());
    let new_big = if !params.icon_big.is_null() { params.icon_big } else { pp_big as HICON };
    let new_small = if !params.icon_small.is_null() { params.icon_small } else { pp_small as HICON };
    unsafe {
        if !new_big.is_null() {
            SendMessageW(hwnd, WM_SETICON, ICON_BIG as WPARAM, new_big as LPARAM);
        }
        if !new_small.is_null() {
            SendMessageW(hwnd, WM_SETICON, ICON_SMALL as WPARAM, new_small as LPARAM);
        }
    }
    let (old_big, old_small) = {
        let mut gi = st.game_icons.lock().unwrap_or_else(|e| e.into_inner());
        let old = *gi;
        *gi = (params.icon_big as usize, params.icon_small as usize);
        old
    };
    unsafe {
        if old_big != 0 && old_big != params.icon_big as usize {
            DestroyIcon(old_big as HICON);
        }
        if old_small != 0 && old_small != params.icon_small as usize {
            DestroyIcon(old_small as HICON);
        }
    }

    st.session_wdata.store(params.wdata, Ordering::Release);
    st.mode.store(MODE_SESSION, Ordering::Release);
    st.launching_ppp_bits.store(0, Ordering::Release);
    st.fullscreen_morphed.store(true, Ordering::Release);
    st.underlay_evicted.store(true, Ordering::Release);
    st.session_restored.store(false, Ordering::Release);
    *st.drag_rect_px.lock().unwrap_or_else(|e| e.into_inner()) = None;
    params.out_gpu = st.gpu.lock().unwrap_or_else(|e| e.into_inner()).take();
    params.accepted = true;

    if !already_fullscreen {
        let (w, h) = (i32::try_from(b.width).unwrap_or(i32::MAX), i32::try_from(b.height).unwrap_or(i32::MAX));
        unsafe {
            if params.hidden {
                SetWindowPos(hwnd, HWND_TOP, b.x, b.y, w, h, SWP_FRAMECHANGED | SWP_NOREDRAW | SWP_HIDEWINDOW | SWP_NOACTIVATE);
                set_dwm_transitions_disabled(hwnd, false);
            } else {
                SetWindowPos(hwnd, HWND_TOP, b.x, b.y, w, h, SWP_FRAMECHANGED | SWP_NOREDRAW | SWP_SHOWWINDOW);
                SetForegroundWindow(hwnd);
                // Keep DWM transitions disabled until `open_shell_launching()` presents
                // the first fullscreen `ShellUi` frame and flushes DWM.
            }
        }
        // Clear extended frame margin AFTER WS_CAPTION is removed so DWM never sees
        // an overlapped window with zero margins mid-morph.
        extend_frame_for_shadow(hwnd, 0);
    } else if unsafe { GetForegroundWindow() != hwnd } {
        unsafe { SetForegroundWindow(hwnd) };
    }
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    st.dpi.store(dpi, Ordering::Release);
    crate::launch::shell_note(&format!(
        "persistent window morphed to session: t+{}ms hwnd={:#x} bounds={}x{} at ({},{}) dpi={dpi} already_fs={already_fullscreen} gpu_reused={}",
        launch_elapsed_ms(),
        hwnd as usize,
        b.width,
        b.height,
        b.x,
        b.y,
        params.out_gpu.is_some()
    ));
}

/// Applies the saved desktop window style and `WINDOWPLACEMENT` (called either immediately
/// or after painting the Library frame and gliding smoothly from fullscreen). Callers keep
/// `DWMWA_TRANSITIONS_FORCEDISABLED` active until after the restored frame presents and
/// `dwm_flush()` completes.
unsafe fn finish_window_restore(hwnd: HWND, st: &ShellState) {
    st.fullscreen_morphed.store(false, Ordering::Release);
    *st.saved_screen_rect.lock().unwrap_or_else(|e| e.into_inner()) = None;
    set_window_corner_preference(hwnd, 0); // DWMWCP_DEFAULT
    st.restoring_placement.store(true, Ordering::Release);
    let couch = st.couch.load(Ordering::Relaxed);
    if let Some(mut wp) = st.saved_wp.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let want_max = wp.showCmd == SW_SHOWMAXIMIZED as u32
            || (wp.showCmd == SW_SHOWMINIMIZED as u32 && (wp.flags & WPF_RESTORETOMAXIMIZED) != 0);
        if wp.showCmd == SW_SHOWMINIMIZED as u32 {
            wp.showCmd = if want_max { SW_SHOWMAXIMIZED as u32 } else { SW_SHOWNORMAL as u32 };
        }
        if want_max {
            // When restoring onto the same monitor the session ran on, set WS_MAXIMIZE
            // directly in GWL_STYLE and position to its maximized work-area rect with
            // SWP_NOREDRAW so WM_NCCALCSIZE strips the title bar on the very first frame
            // and Windows never flashes a non-maximized border/titlebar. When `wp` targets
            // a different monitor (e.g. `--monitor 2` back to Monitor 1), omit WS_MAXIMIZE
            // and skip the same-monitor SetWindowPos so `SetWindowPlacement` transitions
            // straight to SW_SHOWMAXIMIZED on the destination monitor (DWM transitions are
            // already disabled by callers).
            let mut mi: windows_sys::Win32::Graphics::Gdi::MONITORINFO = unsafe { std::mem::zeroed() };
            mi.cbSize = std::mem::size_of::<windows_sys::Win32::Graphics::Gdi::MONITORINFO>() as u32;
            let hmon = unsafe { windows_sys::Win32::Graphics::Gdi::MonitorFromWindow(hwnd, windows_sys::Win32::Graphics::Gdi::MONITOR_DEFAULTTONEAREST) };
            let target_rect = workspace_rect_to_screen(wp.rcNormalPosition);
            let target_hmon = unsafe { windows_sys::Win32::Graphics::Gdi::MonitorFromRect(&target_rect, windows_sys::Win32::Graphics::Gdi::MONITOR_DEFAULTTONEAREST) };
            let got_mi = !hmon.is_null() && hmon == target_hmon && unsafe { windows_sys::Win32::Graphics::Gdi::GetMonitorInfoW(hmon, &mut mi) } != 0;
            let style = if got_mi {
                WS_OVERLAPPEDWINDOW | WS_MAXIMIZE | WS_VISIBLE
            } else {
                WS_OVERLAPPEDWINDOW | WS_VISIBLE
            };
            unsafe {
                SetWindowLongPtrW(hwnd, GWL_STYLE, style as isize);
            }
            if !couch {
                extend_frame_for_shadow(hwnd, 1);
            }
            if got_mi {
                let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
                let pad = unsafe { windows_sys::Win32::UI::HiDpi::GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi) };
                let fx = unsafe { windows_sys::Win32::UI::HiDpi::GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi) } + pad;
                let fy = unsafe { windows_sys::Win32::UI::HiDpi::GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi) } + pad;
                let wr = mi.rcWork;
                unsafe {
                    SetWindowPos(
                        hwnd,
                        std::ptr::null_mut(),
                        wr.left - fx,
                        wr.top - fy,
                        (wr.right - wr.left) + 2 * fx,
                        (wr.bottom - wr.top) + 2 * fy,
                        SWP_NOZORDER | SWP_FRAMECHANGED | SWP_NOREDRAW | SWP_NOACTIVATE,
                    );
                }
            }
            // Restore rcNormalPosition in-place while already maximized (zero un-maximize flash).
            wp.showCmd = SW_SHOWMAXIMIZED as u32;
            unsafe {
                SetWindowPlacement(hwnd, &wp);
                SetWindowPos(hwnd, std::ptr::null_mut(), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED | SWP_NOREDRAW);
                SetForegroundWindow(hwnd);
            }
        } else {
            unsafe {
                SetWindowLongPtrW(hwnd, GWL_STYLE, (WS_OVERLAPPEDWINDOW | WS_VISIBLE) as isize);
            }
            if !couch {
                extend_frame_for_shadow(hwnd, 1);
            }
            unsafe {
                SetWindowPlacement(hwnd, &wp);
                SetWindowPos(hwnd, std::ptr::null_mut(), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED | SWP_NOREDRAW);
                SetForegroundWindow(hwnd);
            }
        }
    } else {
        unsafe {
            SetWindowLongPtrW(hwnd, GWL_STYLE, (WS_OVERLAPPEDWINDOW | WS_VISIBLE) as isize);
        }
        if !couch {
            extend_frame_for_shadow(hwnd, 1);
        }
        unsafe {
            SetWindowPos(hwnd, std::ptr::null_mut(), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED | SWP_NOREDRAW | SWP_SHOWWINDOW);
            SetForegroundWindow(hwnd);
        }
    }
    st.restoring_placement.store(false, Ordering::Release);
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    st.dpi.store(dpi, Ordering::Release);
    st.resized.store(true, Ordering::Release);
    st.repaint.store(true, Ordering::Release);
}

/// Restores the single persistent `hwnd` from borderless Session mode back to idle
/// Launcher mode, reclaiming the live `Gpu` and restoring title and icons. When
/// `defer_geometry` is false, also restores desktop style and `WINDOWPLACEMENT` immediately.
unsafe fn restore_to_launcher(hwnd: HWND, st: &ShellState, keep_fullscreen: bool, defer_geometry: bool, returned_gpu: Option<Gpu>) {
    st.session_wdata.store(std::ptr::null_mut(), Ordering::Release);
    st.mode.store(MODE_LAUNCHER, Ordering::Release);
    st.session_restored.store(!keep_fullscreen, Ordering::Release);
    *st.drag_rect_px.lock().unwrap_or_else(|e| e.into_inner()) = None;
    if let Some(g) = returned_gpu {
        *st.gpu.lock().unwrap_or_else(|e| e.into_inner()) = Some(g);
    }

    let title = wide("PeerParty");
    let (pp_big, pp_small) = *st.peerparty_icons.lock().unwrap_or_else(|e| e.into_inner());
    unsafe {
        SetWindowTextW(hwnd, title.as_ptr());
        if pp_big != 0 {
            SendMessageW(hwnd, WM_SETICON, ICON_BIG as WPARAM, pp_big as LPARAM);
        }
        if pp_small != 0 {
            SendMessageW(hwnd, WM_SETICON, ICON_SMALL as WPARAM, pp_small as LPARAM);
        }
    }
    let (old_big, old_small) = {
        let mut gi = st.game_icons.lock().unwrap_or_else(|e| e.into_inner());
        let old = *gi;
        *gi = (0, 0);
        old
    };
    unsafe {
        if old_big != 0 {
            DestroyIcon(old_big as HICON);
        }
        if old_small != 0 {
            DestroyIcon(old_small as HICON);
        }
        SetCursor(LoadCursorW(std::ptr::null_mut(), IDC_ARROW));
    }

    if !keep_fullscreen && !defer_geometry && !st.couch.load(Ordering::Relaxed) {
        set_dwm_transitions_disabled(hwnd, true);
        unsafe { finish_window_restore(hwnd, st) };
        set_dwm_transitions_disabled(hwnd, false);
    } else if keep_fullscreen || st.couch.load(Ordering::Relaxed) {
        set_dwm_transitions_disabled(hwnd, false);
    }

    st.launching_ppp_bits.store(0, Ordering::Release);
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    st.dpi.store(dpi, Ordering::Release);
    let fg = unsafe { GetForegroundWindow() == hwnd };
    st.focused.store(fg, Ordering::Release);
    {
        let mut ev = st.events.lock().unwrap_or_else(|e| e.into_inner());
        ev.clear();
        ev.push_back(egui::Event::WindowFocused(fg));
    }
    *st.surrogate.lock().unwrap_or_else(|e| e.into_inner()) = None;
    st.resized.store(true, Ordering::Release);
    st.repaint.store(true, Ordering::Release);
    crate::launch::shell_note(&format!(
        "persistent window restored to launcher: hwnd={:#x} keep_fullscreen={keep_fullscreen} defer_geometry={defer_geometry} dpi={dpi}",
        hwnd as usize
    ));
}

fn create_icon(size: usize) -> HICON {
    let rgba = crate::icon_art::icon_rgba(size);
    let mut bgra = vec![0u8; rgba.len()];
    for (src, dst) in rgba.chunks_exact(4).zip(bgra.chunks_exact_mut(4)) {
        dst[0] = src[2];
        dst[1] = src[1];
        dst[2] = src[0];
        dst[3] = src[3];
    }
    unsafe {
        let color = windows_sys::Win32::Graphics::Gdi::CreateBitmap(size as i32, size as i32, 1, 32, bgra.as_ptr().cast());
        let mask_bytes = vec![0u8; (size * size).div_ceil(8)];
        let mask = windows_sys::Win32::Graphics::Gdi::CreateBitmap(size as i32, size as i32, 1, 1, mask_bytes.as_ptr().cast());
        let mut ii = ICONINFO { fIcon: 1, xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
        let icon = CreateIconIndirect(&mut ii);
        windows_sys::Win32::Graphics::Gdi::DeleteObject(color);
        windows_sys::Win32::Graphics::Gdi::DeleteObject(mask);
        icon
    }
}

pub(crate) fn read_clipboard_text(hwnd: HWND) -> Option<String> {
    if unsafe { OpenClipboard(hwnd) } == 0 {
        return None;
    }
    let out = unsafe {
        let h = GetClipboardData(CF_UNICODETEXT);
        if h.is_null() {
            None
        } else {
            let ptr = GlobalLock(h) as *const u16;
            if ptr.is_null() {
                None
            } else {
                let mut len = 0usize;
                while *ptr.add(len) != 0 && len < 65_536 {
                    len += 1;
                }
                let s = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
                GlobalUnlock(h);
                Some(s)
            }
        }
    };
    unsafe { CloseClipboard() };
    out
}

pub(crate) fn write_clipboard_text(hwnd: HWND, text: &str) {
    let w: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    if unsafe { OpenClipboard(hwnd) } == 0 {
        return;
    }
    unsafe {
        EmptyClipboard();
        let bytes = w.len() * 2;
        let h = GlobalAlloc(GMEM_MOVEABLE, bytes);
        if !h.is_null() {
            let dst = GlobalLock(h) as *mut u16;
            if !dst.is_null() {
                std::ptr::copy_nonoverlapping(w.as_ptr(), dst, w.len());
                GlobalUnlock(h);
                SetClipboardData(CF_UNICODETEXT, h);
            }
        }
        CloseClipboard();
    }
}

pub(crate) fn open_url(url: &str) {
    let dll = wide("shell32.dll");
    let h = unsafe { LoadLibraryExW(dll.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if h.is_null() {
        return;
    }
    type ShellExec = unsafe extern "system" fn(HWND, *const u16, *const u16, *const u16, *const u16, i32) -> isize;
    if let Some(p) = unsafe { GetProcAddress(h, c"ShellExecuteW".as_ptr().cast()) } {
        let f: ShellExec = unsafe { std::mem::transmute(p) };
        let op = wide("open");
        let target = wide(url);
        unsafe { f(std::ptr::null_mut(), op.as_ptr(), target.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL) };
    }
}

fn win32_cursor(icon: CursorIcon) -> *const u16 {
    match icon {
        CursorIcon::PointingHand => IDC_HAND,
        CursorIcon::Text => IDC_IBEAM,
        CursorIcon::ResizeHorizontal | CursorIcon::ResizeEast | CursorIcon::ResizeWest => IDC_SIZEWE,
        CursorIcon::ResizeVertical | CursorIcon::ResizeNorth | CursorIcon::ResizeSouth => IDC_SIZENS,
        CursorIcon::ResizeNwSe | CursorIcon::ResizeNorthWest | CursorIcon::ResizeSouthEast => IDC_SIZENWSE,
        CursorIcon::ResizeNeSw | CursorIcon::ResizeNorthEast | CursorIcon::ResizeSouthWest => IDC_SIZENESW,
        CursorIcon::Move | CursorIcon::Grab | CursorIcon::Grabbing => IDC_SIZEALL,
        CursorIcon::NotAllowed | CursorIcon::NoDrop => IDC_NO,
        CursorIcon::Wait | CursorIcon::Progress => IDC_WAIT,
        CursorIcon::Crosshair => IDC_CROSS,
        _ => IDC_ARROW,
    }
}

pub(crate) fn vk_to_egui_key(vk: u32) -> Option<Key> {
    Some(match vk {
        0x08 => Key::Backspace,
        0x09 => Key::Tab,
        0x0D => Key::Enter,
        0x1B => Key::Escape,
        0x20 => Key::Space,
        0x21 => Key::PageUp,
        0x22 => Key::PageDown,
        0x23 => Key::End,
        0x24 => Key::Home,
        0x25 => Key::ArrowLeft,
        0x26 => Key::ArrowUp,
        0x27 => Key::ArrowRight,
        0x28 => Key::ArrowDown,
        0x2D => Key::Insert,
        0x2E => Key::Delete,
        0x30 | 0x60 => Key::Num0,
        0x31 | 0x61 => Key::Num1,
        0x32 | 0x62 => Key::Num2,
        0x33 | 0x63 => Key::Num3,
        0x34 | 0x64 => Key::Num4,
        0x35 | 0x65 => Key::Num5,
        0x36 | 0x66 => Key::Num6,
        0x37 | 0x67 => Key::Num7,
        0x38 | 0x68 => Key::Num8,
        0x39 | 0x69 => Key::Num9,
        0x41 => Key::A,
        0x42 => Key::B,
        0x43 => Key::C,
        0x44 => Key::D,
        0x45 => Key::E,
        0x46 => Key::F,
        0x47 => Key::G,
        0x48 => Key::H,
        0x49 => Key::I,
        0x4A => Key::J,
        0x4B => Key::K,
        0x4C => Key::L,
        0x4D => Key::M,
        0x4E => Key::N,
        0x4F => Key::O,
        0x50 => Key::P,
        0x51 => Key::Q,
        0x52 => Key::R,
        0x53 => Key::S,
        0x54 => Key::T,
        0x55 => Key::U,
        0x56 => Key::V,
        0x57 => Key::W,
        0x58 => Key::X,
        0x59 => Key::Y,
        0x5A => Key::Z,
        0x70 => Key::F1,
        0x71 => Key::F2,
        0x72 => Key::F3,
        0x73 => Key::F4,
        0x74 => Key::F5,
        0x75 => Key::F6,
        0x76 => Key::F7,
        0x77 => Key::F8,
        0x78 => Key::F9,
        0x79 => Key::F10,
        0x7A => Key::F11,
        0x7B => Key::F12,
        0xBB => Key::Plus,
        0xBC => Key::Comma,
        0xBD => Key::Minus,
        0xBE => Key::Period,
        0xBF => Key::Slash,
        0xDB => Key::OpenBracket,
        0xDD => Key::CloseBracket,
        _ => return None,
    })
}

fn lparam_pos(lp: LPARAM, ppp: f32) -> Pos2 {
    let x = (lp & 0xffff) as i16 as f32;
    let y = ((lp >> 16) & 0xffff) as i16 as f32;
    pos2(x / ppp, y / ppp)
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = unsafe { &*(lp as *const CREATESTRUCTW) };
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize) };
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    }
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const ShellState;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    }
    let st = unsafe { &*ptr };

    match msg {
        WM_APP_MORPH_TO_SESSION => {
            if lp != 0 {
                let params = unsafe { &mut *(lp as *mut MorphParams) };
                unsafe { morph_to_session(hwnd, st, params) };
            }
            return 0;
        }
        WM_APP_RESTORE_TO_LAUNCHER => {
            if lp != 0 {
                let params = unsafe { &mut *(lp as *mut RestoreParams) };
                let gpu = params.gpu.take();
                unsafe { restore_to_launcher(hwnd, st, params.keep_fullscreen, params.defer_geometry, gpu) };
            }
            return 0;
        }
        WM_APP_UPDATE_CURSOR => {
            if st.mode.load(Ordering::Acquire) == MODE_SESSION {
                let wd_ptr = st.session_wdata.load(Ordering::Acquire);
                let wd = (!wd_ptr.is_null()).then(|| unsafe { &*wd_ptr });
                let overlay_owns = wp != 0;
                let mut pt = POINT { x: 0, y: 0 };
                let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
                unsafe {
                    if GetCursorPos(&mut pt) != 0 && ScreenToClient(hwnd, &mut pt) != 0 && GetClientRect(hwnd, &mut rc) != 0 {
                        let inside = pt.x >= rc.left && pt.y >= rc.top && pt.x < rc.right && pt.y < rc.bottom;
                        if inside || overlay_owns {
                            SetCursor(crate::host::compositor::win::desired_cursor_at(hwnd, wd));
                        }
                    }
                }
            }
            return 0;
        }
        WM_APP_REPAINT => {
            st.repaint.store(true, Ordering::Release);
            return 0;
        }
        _ => {}
    }

    if st.mode.load(Ordering::Acquire) == MODE_SESSION {
        let wd_ptr = st.session_wdata.load(Ordering::Acquire);
        let wd = (!wd_ptr.is_null()).then(|| unsafe { &*wd_ptr });
        if msg == WM_DPICHANGED {
            let new_dpi = (wp & 0xffff) as u32;
            if new_dpi >= 96 {
                st.dpi.store(new_dpi, Ordering::Release);
            }
            return unsafe { crate::host::compositor::win::handle_session_msg(hwnd, msg, wp, lp, wd) };
        }
        if msg == WM_GETMINMAXINFO {
            return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
        }
        return unsafe { crate::host::compositor::win::handle_session_msg(hwnd, msg, wp, lp, wd) };
    }

    let ppp_bits = st.launching_ppp_bits.load(Ordering::Acquire);
    let ppp = if ppp_bits != 0 { f32::from_bits(ppp_bits) } else { (st.dpi.load(Ordering::Relaxed).max(96) as f32) / 96.0 };
    let push = |ev: egui::Event| {
        st.events.lock().unwrap_or_else(|e| e.into_inner()).push_back(ev);
        st.repaint.store(true, Ordering::Release);
    };

    match msg {
        WM_NCCALCSIZE if wp != 0 && !st.couch.load(Ordering::Relaxed) && !st.fullscreen_morphed.load(Ordering::Acquire) => {
            // Remove the native Windows title bar so our unified 52px top bar IS the title
            // bar, while keeping WS_OVERLAPPEDWINDOW's native Aero Snap, resize, and shadow.
            let params = unsafe { &mut *(lp as *mut NCCALCSIZE_PARAMS) };
            if unsafe { IsZoomed(hwnd) } != 0 {
                let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
                let pad = unsafe { windows_sys::Win32::UI::HiDpi::GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi) };
                let fx = unsafe { windows_sys::Win32::UI::HiDpi::GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi) } + pad;
                let fy = unsafe { windows_sys::Win32::UI::HiDpi::GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi) } + pad;
                params.rgrc[0].left += fx;
                params.rgrc[0].top += fy;
                params.rgrc[0].right -= fx;
                params.rgrc[0].bottom -= fy;
            }
            0
        }
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            // D3D11/DComp owns the entire surface; validate immediately so DefWindowProcW
            // never paints BLACK_BRUSH over the live swap chain.
            unsafe { ValidateRect(hwnd, std::ptr::null()) };
            0
        }
        WM_NCACTIVATE if !st.couch.load(Ordering::Relaxed) && !st.fullscreen_morphed.load(Ordering::Acquire) => {
            // Pass lParam = -1 so Win32 updates activation state without painting default
            // non-client titlebar/border chrome over our custom D3D11 top bar.
            unsafe { DefWindowProcW(hwnd, msg, wp, -1) }
        }
        WM_NCHITTEST if !st.couch.load(Ordering::Relaxed) && !st.fullscreen_morphed.load(Ordering::Acquire) => {
            let hit = unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
            if hit != HTCLIENT as isize {
                return hit;
            }
            let x = (lp & 0xffff) as i16 as i32;
            let y = ((lp >> 16) & 0xffff) as i16 as i32;
            if unsafe { IsZoomed(hwnd) } == 0 {
                let mut wr: RECT = unsafe { std::mem::zeroed() };
                if unsafe { GetWindowRect(hwnd, &mut wr) } != 0 {
                    let border = (6.0 * ppp).round() as i32;
                    let left = x < wr.left + border;
                    let right = x >= wr.right - border;
                    let top = y < wr.top + border;
                    let bottom = y >= wr.bottom - border;
                    let edge = match (left, right, top, bottom) {
                        (true, _, true, _) => Some(HTTOPLEFT as isize),
                        (_, true, true, _) => Some(HTTOPRIGHT as isize),
                        (true, _, _, true) => Some(HTBOTTOMLEFT as isize),
                        (_, true, _, true) => Some(HTBOTTOMRIGHT as isize),
                        (true, _, _, _) => Some(HTLEFT as isize),
                        (_, true, _, _) => Some(HTRIGHT as isize),
                        (_, _, true, _) => Some(HTTOP as isize),
                        (_, _, _, true) => Some(HTBOTTOM as isize),
                        _ => None,
                    };
                    if let Some(res) = edge {
                        return res;
                    }
                }
            }
            if let Some(dr) = *st.drag_rect_px.lock().unwrap_or_else(|e| e.into_inner()) {
                let mut pt = POINT { x, y };
                if unsafe { ScreenToClient(hwnd, &mut pt) } != 0
                    && pt.x >= dr.left
                    && pt.x < dr.right
                    && pt.y >= dr.top
                    && pt.y < dr.bottom
                {
                    return HTCAPTION as isize;
                }
            }
            HTCLIENT as isize
        }
        WM_CLOSE => {
            st.close_requested.store(true, Ordering::Release);
            st.repaint.store(true, Ordering::Release);
            0
        }
        WM_GETMINMAXINFO => {
            let mmi = unsafe { &mut *(lp as *mut MINMAXINFO) };
            mmi.ptMinTrackSize.x = (MIN_W as f32 * ppp).round() as i32;
            mmi.ptMinTrackSize.y = (MIN_H as f32 * ppp).round() as i32;
            0
        }
        WM_SIZE => {
            st.resized.store(true, Ordering::Release);
            st.repaint.store(true, Ordering::Release);
            0
        }
        WM_DPICHANGED => {
            let new_dpi = (wp & 0xffff) as u32;
            if new_dpi >= 96 {
                st.dpi.store(new_dpi, Ordering::Release);
            }
            if !st.restoring_placement.load(Ordering::Acquire) && !st.fullscreen_morphed.load(Ordering::Acquire) {
                let r = unsafe { &*(lp as *const RECT) };
                unsafe {
                    SetWindowPos(hwnd, std::ptr::null_mut(), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                }
            }
            st.resized.store(true, Ordering::Release);
            st.repaint.store(true, Ordering::Release);
            0
        }
        WM_SETFOCUS => {
            st.focused.store(true, Ordering::Release);
            push(egui::Event::WindowFocused(true));
            0
        }
        WM_KILLFOCUS => {
            st.focused.store(false, Ordering::Release);
            push(egui::Event::WindowFocused(false));
            0
        }
        WM_MOUSEMOVE => {
            if !st.pointer_in_client.swap(true, Ordering::AcqRel) {
                let mut tme = windows_sys::Win32::UI::Input::KeyboardAndMouse::TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<windows_sys::Win32::UI::Input::KeyboardAndMouse::TRACKMOUSEEVENT>() as u32,
                    dwFlags: windows_sys::Win32::UI::Input::KeyboardAndMouse::TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::TrackMouseEvent(&mut tme) };
            }
            push(egui::Event::PointerMoved(lparam_pos(lp, ppp)));
            0
        }
        WM_MOUSELEAVE => {
            st.pointer_in_client.store(false, Ordering::Release);
            push(egui::Event::PointerGone);
            0
        }
        WM_NCMOUSEMOVE => {
            if st.pointer_in_client.swap(false, Ordering::AcqRel) {
                push(egui::Event::PointerGone);
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::SetCapture(hwnd) };
            push(egui::Event::PointerButton { pos: lparam_pos(lp, ppp), button: PointerButton::Primary, pressed: true, modifiers: current_modifiers() });
            0
        }
        WM_LBUTTONUP => {
            unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture() };
            push(egui::Event::PointerButton { pos: lparam_pos(lp, ppp), button: PointerButton::Primary, pressed: false, modifiers: current_modifiers() });
            0
        }
        WM_RBUTTONDOWN | WM_RBUTTONDBLCLK => {
            push(egui::Event::PointerButton { pos: lparam_pos(lp, ppp), button: PointerButton::Secondary, pressed: true, modifiers: current_modifiers() });
            0
        }
        WM_RBUTTONUP => {
            push(egui::Event::PointerButton { pos: lparam_pos(lp, ppp), button: PointerButton::Secondary, pressed: false, modifiers: current_modifiers() });
            0
        }
        WM_MBUTTONDOWN => {
            push(egui::Event::PointerButton { pos: lparam_pos(lp, ppp), button: PointerButton::Middle, pressed: true, modifiers: current_modifiers() });
            0
        }
        WM_MBUTTONUP => {
            push(egui::Event::PointerButton { pos: lparam_pos(lp, ppp), button: PointerButton::Middle, pressed: false, modifiers: current_modifiers() });
            0
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp >> 16) as u16 as i16) as f32 / 120.0;
            push(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: vec2(0.0, delta * 120.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: current_modifiers(),
            });
            0
        }
        WM_MOUSEHWHEEL => {
            let delta = ((wp >> 16) as u16 as i16) as f32 / 120.0;
            push(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: vec2(-delta * 120.0, 0.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: current_modifiers(),
            });
            0
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = wp as u32;
            let mods = current_modifiers();
            let repeat = (lp & (1 << 30)) != 0;
            if mods.ctrl && !mods.alt {
                match vk {
                    0x43 => push(egui::Event::Copy),
                    0x58 => push(egui::Event::Cut),
                    0x56 => {
                        if let Some(txt) = read_clipboard_text(hwnd) {
                            push(egui::Event::Paste(txt));
                        }
                    }
                    _ => {}
                }
            }
            if let Some(key) = vk_to_egui_key(vk) {
                push(egui::Event::Key { key, physical_key: Some(key), pressed: true, repeat, modifiers: mods });
            }
            if msg == WM_SYSKEYDOWN && vk == 0x73 {
                return unsafe { DefWindowProcW(hwnd, msg, wp, lp) }; // Alt+F4
            }
            0
        }
        WM_KEYUP | WM_SYSKEYUP => {
            if let Some(key) = vk_to_egui_key(wp as u32) {
                push(egui::Event::Key { key, physical_key: Some(key), pressed: false, repeat: false, modifiers: current_modifiers() });
            }
            0
        }
        WM_CHAR => {
            let unit = wp as u16;
            let mut sur = st.surrogate.lock().unwrap_or_else(|e| e.into_inner());
            let ch = if (0xD800..=0xDBFF).contains(&unit) {
                *sur = Some(unit);
                None
            } else if (0xDC00..=0xDFFF).contains(&unit) {
                sur.take().and_then(|hi| char::decode_utf16([hi, unit]).next()?.ok())
            } else {
                *sur = None;
                char::from_u32(u32::from(unit))
            };
            if let Some(c) = ch
                && !c.is_control()
            {
                push(egui::Event::Text(c.to_string()));
            }
            0
        }
        WM_SETCURSOR => {
            if (lp & 0xffff) as u32 == HTCLIENT {
                let icon = *st.cursor.lock().unwrap_or_else(|e| e.into_inner());
                unsafe { SetCursor(LoadCursorW(std::ptr::null_mut(), win32_cursor(icon))) };
                return 1;
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

fn want_couch_fullscreen() -> bool {
    if let Ok(v) = std::env::var("PEERPARTY_COUCH") {
        let v = v.trim();
        if v == "1" || v.eq_ignore_ascii_case("true") {
            return true;
        }
        if v == "0" || v.eq_ignore_ascii_case("false") {
            return false;
        }
    }
    std::env::var_os("SteamDeck").is_some_and(|v| v == "1")
        || std::env::var_os("SteamGamepadUI").is_some_and(|v| v == "1")
        || std::env::var_os("GAMESCOPE_WAYLAND_DISPLAY").is_some()
}

/// Runs PeerParty's Unified Win32 + D3D11 GPU Compositor Shell.
pub fn run(after_update: bool, moved: bool) -> Result<(), String> {
    if !platform::first_launcher(after_update) {
        return Ok(());
    }
    crate::host::desktop_dpi_aware();
    let settings = Settings::load();
    crate::i18n::set(&settings.prefs.language);
    theme::set_effects(settings.prefs.effects);

    let state = Arc::new(ShellState::default());
    let class = wide("peerparty-shell");
    let title = wide("PeerParty");
    let module = unsafe { GetModuleHandleW(std::ptr::null()) };
    let icon_big = create_icon(128);
    let icon_small = create_icon(32);

    static REG: std::sync::Once = std::sync::Once::new();
    REG.call_once(|| {
        let wc = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wnd_proc),
            hInstance: module,
            hCursor: unsafe { LoadCursorW(std::ptr::null_mut(), IDC_ARROW) },
            // Own all painting via DirectComposition (`WM_ERASEBKGND => 1`, `WM_PAINT =>
            // ValidateRect`) so Windows never auto-fills `BLACK_BRUSH` across style/size changes.
            hbrBackground: std::ptr::null_mut(),
            lpszClassName: class.as_ptr(),
            ..unsafe { std::mem::zeroed() }
        };
        unsafe { RegisterClassW(&wc) };
    });

    let couch = want_couch_fullscreen();
    state.couch.store(couch, Ordering::Release);
    *state.peerparty_icons.lock().unwrap_or_else(|e| e.into_inner()) = (icon_big as usize, icon_small as usize);
    let mon = crate::host::primary_monitor_bounds();
    let sys_dpi = unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForSystem() }.max(96);
    state.dpi.store(sys_dpi, Ordering::Release);
    let sys_scale = sys_dpi as f32 / 96.0;
    let monitors = crate::host::MonitorBounds::all();
    let (style, x, y, w, h, maximize) = compute_initial_window_on(couch, settings.window, &monitors, mon, sys_scale);
    crate::launch::shell_note(&format!(
        "startup: couch={couch} primary={}x{} at ({},{}) mon_dpi={} sys_dpi={} saved={:?} -> create {}x{} at ({},{}) max={maximize}",
        mon.width, mon.height, mon.x, mon.y, mon.dpi, sys_dpi, settings.window, w, h, x, y
    ));

    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_APPWINDOW,
            class.as_ptr(),
            title.as_ptr(),
            style,
            x,
            y,
            w,
            h,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            module,
            Arc::as_ptr(&state) as *const _,
        )
    };
    if hwnd.is_null() {
        return Err("failed to create PeerParty D3D11 shell window".into());
    }
    set_dark_titlebar(hwnd);
    if !couch {
        extend_frame_for_shadow(hwnd, 1);
    }
    unsafe {
        SendMessageW(hwnd, WM_SETICON, ICON_BIG as WPARAM, icon_big as LPARAM);
        SendMessageW(hwnd, WM_SETICON, ICON_SMALL as WPARAM, icon_small as LPARAM);
        if !couch {
            // Apply WM_NCCALCSIZE before showing so the native title bar never flashes.
            SetWindowPos(hwnd, std::ptr::null_mut(), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED);
        }
        ShowWindow(hwnd, if maximize { SW_SHOWMAXIMIZED } else { SW_SHOWNORMAL });
        windows_sys::Win32::Graphics::Gdi::UpdateWindow(hwnd);
    }
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    state.dpi.store(dpi, Ordering::Release);
    let (cw0, ch0) = client_size(hwnd);
    crate::launch::shell_note(&format!("window created: hwnd={:#x} dpi={dpi} client={cw0}x{ch0}", hwnd as usize));

    let mut ctx = make_egui_context(hwnd);

    let mut app_slot = Some(Box::new(App::new(ctx.clone(), settings)));
    if let Some(app) = app_slot.as_mut() {
        app.enable_inprocess_split();
        if moved {
            app.say(t!("settings.portable_moved", folder = platform::data_dir().display()), true);
        }
    }

    let initial_gpu = Gpu::start(hwnd).ok_or_else(|| {
        crate::launch::shell_note("error: Gpu::start failed at shell startup");
        "failed to initialize Direct3D 11 compositor shell".to_string()
    })?;
    initial_gpu.set_transparency(false);
    *state.gpu.lock().unwrap_or_else(|e| e.into_inner()) = Some(initial_gpu);
    crate::launch::shell_note("d3d11 shell swap chain ready");

    let started = Instant::now();
    let mut next_repaint: Option<Instant> = Some(Instant::now());
    let mut last_place_check = Instant::now();

    struct ActiveSession {
        launch_meta: Arc<Mutex<(String, u8, Vec<peerparty_protocol::session::PaneSlot>, bool, Instant)>>,
        lib_count: usize,
        overlay_scale: f32,
        done_rx: std::sync::mpsc::Receiver<(String, String, u8, Result<u32, String>, Option<crate::ui::SwitchGameRequest>)>,
        join: Option<std::thread::JoinHandle<()>>,
    }
    let mut active_session: Option<ActiveSession> = None;

    loop {
        // Pump all pending Win32 messages first.
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        while unsafe { PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
            if msg.message == WM_QUIT {
                state.close_requested.store(true, Ordering::Release);
            }
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if state.close_requested.load(Ordering::Acquire) {
            if active_session.is_some() {
                // Ask the running session to close and stay in the loop until its thread
                // finishes cleanly so we never destroy `hwnd` underneath a live session.
                crate::host::close_session();
            } else {
                break;
            }
        }

        // Start a split-screen session on a dedicated thread so this single persistent
        // window stays visible, renders the Launching `Session` tab, and morphs in-place
        // into the live GPU compositor with zero vanish or D3D11 teardown.
        if active_session.is_none()
            && let Some((key, name, args, split_players)) = app_slot.as_mut().and_then(|a| a.take_inprocess_split())
        {
            mark_launch_start();
            let lib_count = app_slot.as_ref().map_or(0, |a| a.library_count());
            let overlay_scale = app_slot.as_ref().map_or(1.0, |a| a.overlay_scale());
            let target_bounds = target_monitor_from_args(&args);
            let launching_slots = crate::ui::shell_chrome::launching_slots_from_args(&args, usize::from(split_players));
            let staggered = crate::ui::shell_chrome::launching_is_staggered(&args, usize::from(split_players));
            state.session_restored.store(false, Ordering::Release);
            crate::launch::shell_note(&format!("in-process split-screen start: t+0ms players={split_players} staggered={staggered}"));
            ctx.forget_all_images();
            if let Some(mut app) = app_slot.take() {
                if !couch {
                    app.save_window_place(window_place(hwnd));
                }
                app.clear_cached_textures();
                crate::host::stash_launcher_app(app);
            }
            // Morph to borderless fullscreen *once* immediately on launch start so the
            // window never jumps or flickers when `morph_to_session` attaches.
            if !couch && !state.fullscreen_morphed.load(Ordering::Acquire) {
                let morph_start = Instant::now();
                save_window_placement_if_needed(hwnd, &state);
                if unsafe { IsIconic(hwnd) } != 0 {
                    unsafe { ShowWindow(hwnd, SW_RESTORE) };
                }
                let from_size = client_size(hwnd);
                let target_size = (target_bounds.width.max(1), target_bounds.height.max(1));
                let use_dcomp_pre_resize = state.gpu.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(Gpu::is_composition);
                // Freeze the last clean Library frame while preparing Launching meshes so
                // the render thread never races ahead to present a stale Library frame at
                // the expanded fullscreen size.
                if let Some(g) = state.gpu.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                    g.set_hold_frame(true);
                }
                struct ClearSizeOverride<'a>(&'a ShellState);
                impl Drop for ClearSizeOverride<'_> {
                    fn drop(&mut self) {
                        if let Some(g) = self.0.gpu.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                            g.clear_target_size_override();
                            g.set_hold_frame(false);
                        }
                    }
                }
                let _clear_override = ClearSizeOverride(&state);
                let build_launching = |size: (u32, u32)| -> Option<(EguiLayer, egui::TexturesDelta)> {
                    if unsafe { IsIconic(hwnd) } != 0 {
                        return None;
                    }
                    let dpi_now = if use_dcomp_pre_resize && target_bounds.dpi >= 96 {
                        target_bounds.dpi
                    } else {
                        unsafe { GetDpiForWindow(hwnd) }.max(96)
                    };
                    state.dpi.store(dpi_now, Ordering::Release);
                    let (cw, ch) = size;
                    let ppp = launching_ppp(dpi_now, overlay_scale);
                    state.launching_ppp_bits.store(ppp.to_bits(), Ordering::Release);
                    let screen = vec2(cw as f32 / ppp, ch as f32 / ppp);
                    let mut raw = egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, screen)),
                        time: Some(started.elapsed().as_secs_f64()),
                        focused: state.focused.load(Ordering::Acquire),
                        ..Default::default()
                    };
                    raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(ppp);
                    let out = ctx.run_ui(raw, |ui| {
                        let _ = crate::ui::shell_chrome::draw_launching_shell(
                            ui,
                            screen,
                            &name,
                            usize::from(split_players),
                            &launching_slots,
                            staggered,
                            lib_count,
                            false,
                            false,
                        );
                    });
                    let shapes = ctx.tessellate(out.shapes, ppp);
                    Some((EguiLayer { shapes, pixels_per_point: ppp }, out.textures_delta))
                };
                let present_launching = |frame: Option<(EguiLayer, egui::TexturesDelta)>, size: (u32, u32), dcomp_override: bool| {
                    let Some((layer, mut delta)) = frame else { return };
                    let guard = state.gpu.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(g) = guard.as_ref() {
                        let before = g.present_seq();
                        if dcomp_override {
                            g.set_underlay_with_size_override(Some(layer), delta, Some(size));
                        } else {
                            g.set_underlay(Some(layer), delta);
                        }
                        g.wait_for_present_size(hwnd, before, size, Duration::from_millis(120));
                    } else {
                        delta.clear();
                    }
                };
                // Warm up pass 0 and pre-tessellate pass 1 on CPU BEFORE touching the window or
                // VSync boundary. When resizing from maximized/windowed on DirectComposition,
                // align to a fresh VSync via `dwm_flush()` and then immediately run
                // `Present(0, 0)` + `Commit()` + `SetWindowLongPtrW` + `SetWindowPos` inside
                // that single DWM frame so the taskbar hides and the expanded Launching frame
                // land atomically on the exact same VSync (zero 1-frame taskbar clip/jump).
                let pre_size = if use_dcomp_pre_resize { target_size } else { client_size(hwnd) };
                if let Some((_, mut warm_delta)) = build_launching(pre_size) {
                    if let Some(g) = state.gpu.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                        g.queue_underlay_delta(warm_delta);
                    } else {
                        warm_delta.clear();
                    }
                }
                let ready_frame = build_launching(pre_size);
                set_dwm_transitions_disabled(hwnd, true);
                set_window_corner_preference(hwnd, 1); // DWMWCP_DONOTROUND
                let was_zoomed = unsafe { IsZoomed(hwnd) != 0 };
                let need_vsync_align = use_dcomp_pre_resize && (from_size != target_size || was_zoomed);
                if need_vsync_align {
                    dwm_flush();
                }
                let commit_start = Instant::now();
                present_launching(ready_frame, pre_size, use_dcomp_pre_resize);
                let pre_done = Instant::now();
                let (bw, bh) = (
                    i32::try_from(target_bounds.width).unwrap_or(i32::MAX),
                    i32::try_from(target_bounds.height).unwrap_or(i32::MAX),
                );
                state.fullscreen_morphed.store(true, Ordering::Release);
                *state.drag_rect_px.lock().unwrap_or_else(|e| e.into_inner()) = None;
                unsafe {
                    let was_visible = IsWindowVisible(hwnd) != 0;
                    let is_fg = was_visible && GetForegroundWindow() == hwnd;
                    let style = if was_visible { COMPOSITOR_STYLE } else { COMPOSITOR_STYLE & !WS_VISIBLE };
                    SetWindowLongPtrW(hwnd, GWL_STYLE, style as isize);
                    let (insert_after, flags) = early_morph_swp_target(was_visible, is_fg);
                    SetWindowPos(
                        hwnd,
                        insert_after,
                        target_bounds.x,
                        target_bounds.y,
                        bw,
                        bh,
                        flags,
                    );
                }
                // Strip the extended DWM frame margin AFTER WS_CAPTION is removed so DWM
                // never sees an overlapped window with zero margins mid-morph.
                extend_frame_for_shadow(hwnd, 0);
                let swp_done = Instant::now();
                if !use_dcomp_pre_resize {
                    let post_size = client_size(hwnd);
                    let post_frame = build_launching(post_size);
                    present_launching(post_frame, post_size, false);
                }
                dwm_flush();
                set_dwm_transitions_disabled(hwnd, false);
                let (after_w, after_h) = client_size(hwnd);
                crate::launch::shell_note(&format!(
                    "early fullscreen morph: t+{}ms (align={}ms pre_present={}ms swp={}ms flush={}ms dcomp_pre={use_dcomp_pre_resize} {}x{} -> {after_w}x{after_h})",
                    launch_elapsed_ms(),
                    commit_start.duration_since(morph_start).as_millis(),
                    pre_done.duration_since(commit_start).as_millis(),
                    swp_done.duration_since(pre_done).as_millis(),
                    swp_done.elapsed().as_millis(),
                    from_size.0,
                    from_size.1,
                ));
            }
            crate::host::set_unified_shell_mode(true);
            crate::host::register_persistent_shell(hwnd as usize);
            let (tx, rx) = std::sync::mpsc::channel();
            let hwnd_raw = hwnd as usize;
            let launch_meta = Arc::new(Mutex::new((name.clone(), split_players, launching_slots, staggered, Instant::now())));
            let t_meta = launch_meta.clone();
            let t_name = name;
            match std::thread::Builder::new().name("peerparty-session".into()).spawn(move || {
                let mut cur_key = key;
                let mut cur_name = t_name;
                let mut cur_args = args;
                let mut cur_players = split_players;
                let mut res;
                let mut pending_non_split_switch = None;
                loop {
                    res = crate::cli::run_launch_in_process(&cur_args);
                    if let Some(req) = crate::host::take_pending_switch_game() {
                        if req.split_players >= 2 {
                            crate::launch::shell_note(&format!(
                                "in-process split->split switch: launching {} ({}P) directly in the same window",
                                req.name, req.split_players
                            ));
                            let next_slots = crate::ui::shell_chrome::launching_slots_from_args(&req.args, usize::from(req.split_players));
                            let next_staggered = crate::ui::shell_chrome::launching_is_staggered(&req.args, usize::from(req.split_players));
                            *t_meta.lock().unwrap_or_else(|e| e.into_inner()) = (req.name.clone(), req.split_players, next_slots, next_staggered, Instant::now());
                            cur_key = req.key;
                            cur_name = req.name;
                            cur_args = req.args;
                            cur_players = req.split_players;
                            unsafe { PostMessageW(hwnd_raw as HWND, WM_APP_REPAINT, 0, 0) };
                            continue;
                        }
                        pending_non_split_switch = Some(req);
                    }
                    break;
                }
                let _ = tx.send((cur_key, cur_name, cur_players, res, pending_non_split_switch));
                unsafe { PostMessageW(hwnd_raw as HWND, WM_APP_REPAINT, 0, 0) };
            }) {
                Ok(handle) => {
                    active_session = Some(ActiveSession {
                        launch_meta,
                        lib_count,
                        overlay_scale,
                        done_rx: rx,
                        join: Some(handle),
                    });
                }
                Err(e) => {
                    crate::host::set_unified_shell_mode(false);
                    crate::host::clear_persistent_shell();
                    state.launching_ppp_bits.store(0, Ordering::Release);
                    if !couch && state.fullscreen_morphed.load(Ordering::Acquire) {
                        set_dwm_transitions_disabled(hwnd, true);
                        unsafe { finish_window_restore(hwnd, &state) };
                        dwm_flush();
                        set_dwm_transitions_disabled(hwnd, false);
                    }
                    let mut app = crate::host::take_returned_launcher_app().unwrap_or_else(|| {
                        let mut fresh = Box::new(App::new(ctx.clone(), Settings::load()));
                        fresh.enable_inprocess_split();
                        fresh
                    });
                    app.detach_embedded();
                    app.say(format!("Failed to start session thread: {e}"), false);
                    app_slot = Some(app);
                }
            }
            state.repaint.store(true, Ordering::Release);
            next_repaint = Some(Instant::now());
        }

        // Advance active in-process split-screen session lifecycle on this single window.
        if let Some(sess) = active_session.as_mut() {
            let in_session = state.mode.load(Ordering::Acquire) == MODE_SESSION;

            let finished = match sess.done_rx.try_recv() {
                Ok(v) => Some(Ok(v)),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(Err(())),
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
            };
            if let Some(outcome) = finished {
                let sess = active_session.take().unwrap();
                if let Some(j) = sess.join {
                    let _ = j.join();
                }
                crate::host::set_unified_shell_mode(false);
                crate::host::clear_persistent_shell();
                // Safety net: if the session thread panicked while still in MODE_SESSION,
                // reclaim launcher mode immediately (keeping geometry deferred until we
                // paint the first Library frame so there is zero black flash).
                if state.mode.load(Ordering::Acquire) == MODE_SESSION {
                    unsafe { restore_to_launcher(hwnd, &state, false, true, None) };
                }
                let mut app = crate::host::take_returned_launcher_app().unwrap_or_else(|| {
                    let mut fresh = Box::new(App::new(ctx.clone(), Settings::load()));
                    fresh.enable_inprocess_split();
                    fresh
                });
                app.detach_embedded();
                if state.close_requested.load(Ordering::Acquire) {
                    app_slot = Some(app);
                    break;
                }
                let (fallback_name, fallback_players) = {
                    let g = sess.launch_meta.lock().unwrap_or_else(|e| e.into_inner());
                    (g.0.clone(), g.1)
                };
                let (key, name, split_players, res, pending_non_split_switch) = match outcome {
                    Ok(v) => v,
                    Err(()) => (String::new(), fallback_name, fallback_players, Err("session thread exited unexpectedly".into()), None),
                };
                let evicted = state.underlay_evicted.swap(false, Ordering::AcqRel);
                crate::launch::shell_note(&format!(
                    "in-process split-screen ended: result={res:?} evicted={evicted} switch={}",
                    pending_non_split_switch.as_ref().map_or("none", |r| r.name.as_str())
                ));
                // Ensure the persistent `Gpu` is present (it was returned by `HostWindow::drop`;
                // only fall back to recreating it if the session thread panicked without returning it).
                {
                    let mut gg = state.gpu.lock().unwrap_or_else(|e| e.into_inner());
                    if gg.is_none() {
                        *gg = Gpu::start(hwnd);
                    }
                    if let Some(g) = gg.as_ref() {
                        g.set_transparency(false);
                    }
                }
                if state.gpu.lock().unwrap_or_else(|e| e.into_inner()).is_none() {
                    crate::launch::shell_note("error: Gpu::start failed after session exit");
                    app_slot = Some(app);
                    break;
                }
                let dpi_now = unsafe { GetDpiForWindow(hwnd) }.max(96);
                state.dpi.store(dpi_now, Ordering::Release);
                state.launching_ppp_bits.store(0, Ordering::Release);
                if evicted {
                    // Underlay texture cache was evicted during gameplay: start a clean
                    // `egui::Context` so the font atlas and covers upload cleanly to the
                    // reused `Gpu` with zero partial-patch misses.
                    ctx = make_egui_context(hwnd);
                }
                app.reset_gpu_context(ctx.clone());
                app.on_inprocess_split_ended(&key, &name, split_players, res);
                if let Some(req) = pending_non_split_switch {
                    app.queue_inprocess_switch(req);
                }

                // Queue `TexturesDelta` directly into `Gpu` in pass order during offscreen
                // warm-up so font-atlas and decoded cover textures are never lost if the
                // window minimizes or closes before the first `set_underlay`.
                if evicted && unsafe { IsIconic(hwnd) } == 0 {
                    let (cw, ch) = client_size(hwnd);
                    let dpi_cur = unsafe { GetDpiForWindow(hwnd) }.max(96);
                    state.dpi.store(dpi_cur, Ordering::Release);
                    let ppp = dpi_cur as f32 / 96.0;
                    let screen = vec2(cw as f32 / ppp, ch as f32 / ppp);
                    let warm_start = Instant::now();
                    for pass in 0..2 {
                        let mut raw = egui::RawInput {
                            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, screen)),
                            time: Some(started.elapsed().as_secs_f64()),
                            focused: state.focused.load(Ordering::Acquire),
                            ..Default::default()
                        };
                        raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(ppp);
                        app.set_window_chrome(!couch, unsafe { IsZoomed(hwnd) != 0 });
                        app.step_logic(&ctx);
                        let out = ctx.run_ui(raw, |ui| app.draw_frame(ui));
                        if let Some(g) = state.gpu.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                            g.queue_underlay_delta(out.textures_delta);
                        } else {
                            let mut td = out.textures_delta;
                            td.clear();
                        }
                        if pass == 0 {
                            // Give background cover-art decoders up to ~45 ms to finish
                            // visible thumbnails before pass 1 settles Frame 0 layout.
                            while warm_start.elapsed() < Duration::from_millis(45) {
                                if !ctx.has_requested_repaint() && !state.repaint.swap(false, Ordering::AcqRel) {
                                    break;
                                }
                                std::thread::sleep(Duration::from_millis(6));
                            }
                        }
                    }
                }

                // Helper to paint one Library frame and optionally wait for DXGI Present()
                // at the current client size.
                let mut paint_library = |wait_timeout: Option<Duration>, maximized_override: Option<bool>| {
                    if unsafe { IsIconic(hwnd) } != 0 {
                        return;
                    }
                    let (cw, ch) = client_size(hwnd);
                    let dpi_cur = unsafe { GetDpiForWindow(hwnd) }.max(96);
                    state.dpi.store(dpi_cur, Ordering::Release);
                    let ppp = dpi_cur as f32 / 96.0;
                    let screen = vec2(cw as f32 / ppp, ch as f32 / ppp);
                    let mut raw = egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, screen)),
                        time: Some(started.elapsed().as_secs_f64()),
                        focused: state.focused.load(Ordering::Acquire),
                        ..Default::default()
                    };
                    raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(ppp);
                    app.set_window_chrome(!couch, maximized_override.unwrap_or_else(|| unsafe { IsZoomed(hwnd) != 0 }));
                    app.step_logic(&ctx);
                    let out = ctx.run_ui(raw, |ui| app.draw_frame(ui));
                    let shapes = ctx.tessellate(out.shapes, ppp);
                    let guard = state.gpu.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(g) = guard.as_ref() {
                        let before = g.present_seq();
                        g.set_underlay(Some(EguiLayer { shapes, pixels_per_point: ppp }), out.textures_delta);
                        if let Some(timeout) = wait_timeout {
                            g.wait_for_present_size(hwnd, before, (cw, ch), timeout);
                        }
                    } else {
                        let mut td = out.textures_delta;
                        td.clear();
                    }
                };

                // Restore desktop window chrome & placement (if morphed and not couch) without
                // black flashes or DWM bounce animations.
                if !couch && state.fullscreen_morphed.load(Ordering::Acquire) {
                    let glide_target = (*state.saved_screen_rect.lock().unwrap_or_else(|e| e.into_inner()))
                        .map(clamp_glide_target_to_surviving_monitor);
                    if let Some(dst) = glide_target {
                        // Paint warmed-up Library first while still borderless fullscreen so the
                        // glide starts on a live Library frame with zero black/stale flash.
                        paint_library(Some(Duration::from_millis(120)), Some(false));
                        let mut src: RECT = unsafe { std::mem::zeroed() };
                        if unsafe { GetWindowRect(hwnd, &mut src) } != 0
                            && (src.left != dst.left || src.top != dst.top || src.right != dst.right || src.bottom != dst.bottom)
                        {
                            // Smooth 180 ms cubic ease-out glide from fullscreen down to the saved
                            // screen-space windowed rect while continuously rendering the live Library.
                            state.restoring_placement.store(true, Ordering::Release);
                            let glide_start = Instant::now();
                            let glide_dur = Duration::from_millis(180);
                            loop {
                                let t = (glide_start.elapsed().as_secs_f32() / glide_dur.as_secs_f32()).clamp(0.0, 1.0);
                                let ease = 1.0 - (1.0 - t).powi(3);
                                let lerp_i = |a: i32, b: i32| (a as f32 + (b - a) as f32 * ease).round() as i32;
                                let x = lerp_i(src.left, dst.left);
                                let y = lerp_i(src.top, dst.top);
                                let w = (lerp_i(src.right, dst.right) - x).max(MIN_W);
                                let h = (lerp_i(src.bottom, dst.bottom) - y).max(MIN_H);
                                unsafe {
                                    SetWindowPos(hwnd, std::ptr::null_mut(), x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
                                }
                                let mut m: MSG = unsafe { std::mem::zeroed() };
                                while unsafe { PeekMessageW(&mut m, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
                                    if m.message == WM_QUIT {
                                        state.close_requested.store(true, Ordering::Release);
                                    }
                                    unsafe {
                                        TranslateMessage(&m);
                                        DispatchMessageW(&m);
                                    }
                                }
                                if state.close_requested.load(Ordering::Acquire) {
                                    break;
                                }
                                paint_library(Some(Duration::from_millis(20)), Some(false));
                                if t >= 1.0 {
                                    break;
                                }
                                std::thread::sleep(Duration::from_millis(4));
                            }
                            state.restoring_placement.store(false, Ordering::Release);
                        }
                        if state.close_requested.load(Ordering::Acquire) {
                            app_slot = Some(app);
                            break;
                        }
                        set_dwm_transitions_disabled(hwnd, true);
                        unsafe { finish_window_restore(hwnd, &state) };
                        paint_library(Some(Duration::from_millis(120)), None);
                        dwm_flush();
                        set_dwm_transitions_disabled(hwnd, false);
                    } else {
                        // Restoring to maximized: paint warmed-up Library at fullscreen first with
                        // the maximized chrome glyph so DWM holds a live Library frame during the
                        // style/size swap, then restore atomically with DWM transitions disabled.
                        paint_library(Some(Duration::from_millis(120)), Some(true));
                        set_dwm_transitions_disabled(hwnd, true);
                        unsafe { finish_window_restore(hwnd, &state) };
                        paint_library(Some(Duration::from_millis(120)), Some(true));
                        dwm_flush();
                        set_dwm_transitions_disabled(hwnd, false);
                    }
                } else {
                    paint_library(Some(Duration::from_millis(120)), None);
                }

                state.session_restored.store(false, Ordering::Release);
                app_slot = Some(app);
                state.resized.store(true, Ordering::Release);
                state.repaint.store(true, Ordering::Release);
                next_repaint = Some(Instant::now());
                continue;
            }

            if in_session || state.session_restored.load(Ordering::Acquire) || unsafe { IsIconic(hwnd) } != 0 {
                // `HostWindow` owns `Gpu` and renders live gameplay on the compositor thread,
                // the session is draining after `WM_APP_RESTORE_TO_LAUNCHER` (do not flash
                // `draw_launching_shell`), or the window is minimized.
                let wait_ms = if in_session { 100 } else { 16 };
                unsafe {
                    MsgWaitForMultipleObjects(0, std::ptr::null(), 0, wait_ms, QS_ALLINPUT);
                }
                continue;
            }

            // If returning from a split->split game whose underlay textures were evicted,
            // recreate `ctx` before drawing the Launching `Session` tab for the next game.
            if state.underlay_evicted.swap(false, Ordering::AcqRel) {
                ctx = make_egui_context(hwnd);
            }
            let (cur_name, cur_players, cur_slots, cur_staggered) = {
                let g = sess.launch_meta.lock().unwrap_or_else(|e| e.into_inner());
                (g.0.clone(), g.1, g.2.clone(), g.3)
            };

            // Still booting before `HostWindow::attach_persistent` morphs this window: render
            // the animated Launching `Session` tab at 60 FPS on our live `Gpu`.
            let (cw, ch) = client_size(hwnd);
            let ppp = launching_ppp(state.dpi.load(Ordering::Relaxed), sess.overlay_scale);
            state.launching_ppp_bits.store(ppp.to_bits(), Ordering::Release);
            let screen = vec2(cw as f32 / ppp, ch as f32 / ppp);
            let events: Vec<egui::Event> = state.events.lock().unwrap_or_else(|e| e.into_inner()).drain(..).collect();
            let mut raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, screen)),
                time: Some(started.elapsed().as_secs_f64()),
                focused: state.focused.load(Ordering::Acquire),
                events,
                ..Default::default()
            };
            raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(ppp);
            let maximized = unsafe { IsZoomed(hwnd) != 0 };
            let show_controls = !couch && !state.fullscreen_morphed.load(Ordering::Acquire);
            let mut cancel = false;
            let mut chrome_act = None;
            let mut drag_rect = None;
            let out = ctx.run_ui(raw, |ui| {
                (cancel, chrome_act, drag_rect) = crate::ui::shell_chrome::draw_launching_shell(
                    ui,
                    screen,
                    &cur_name,
                    usize::from(cur_players),
                    &cur_slots,
                    cur_staggered,
                    sess.lib_count,
                    maximized,
                    show_controls,
                );
            });
            let popup_open = egui::Popup::is_any_open(&ctx);
            *state.drag_rect_px.lock().unwrap_or_else(|e| e.into_inner()) =
                if !couch && !state.fullscreen_morphed.load(Ordering::Acquire) && !popup_open {
                    drag_rect.map(|r| rect_to_px(r, ppp))
                } else {
                    None
                };
            *state.cursor.lock().unwrap_or_else(|e| e.into_inner()) = out.platform_output.cursor_icon;
            if cancel {
                crate::host::close_session();
            }
            if let Some(act) = chrome_act {
                match act {
                    crate::ui::shell_chrome::WindowChromeAction::Minimize => {
                        unsafe { ShowWindow(hwnd, SW_MINIMIZE) };
                    }
                    crate::ui::shell_chrome::WindowChromeAction::ToggleMaximize => {
                        unsafe { ShowWindow(hwnd, if maximized { SW_RESTORE } else { SW_MAXIMIZE }) };
                    }
                    crate::ui::shell_chrome::WindowChromeAction::Close => {
                        state.close_requested.store(true, Ordering::Release);
                    }
                }
            }
            let shapes = ctx.tessellate(out.shapes, ppp);
            if let Some(g) = state.gpu.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                g.set_underlay(Some(EguiLayer { shapes, pixels_per_point: ppp }), out.textures_delta);
            } else {
                let mut td = out.textures_delta;
                td.clear();
            }
            unsafe {
                MsgWaitForMultipleObjects(0, std::ptr::null(), 0, 16, QS_ALLINPUT);
            }
            continue;
        }

        let Some(app) = app_slot.as_mut() else {
            break;
        };

        if let Some(at) = DELAYED_REPAINT.lock().unwrap_or_else(|e| e.into_inner()).take() {
            next_repaint = Some(next_repaint.map_or(at, |t| t.min(at)));
        }
        let due = next_repaint.is_some_and(|t| Instant::now() >= t);
        let need_paint = state.repaint.swap(false, Ordering::AcqRel) || state.resized.swap(false, Ordering::AcqRel) || due;
        if need_paint && unsafe { IsIconic(hwnd) } == 0 {
            let (cw, ch) = client_size(hwnd);
            let ppp = (state.dpi.load(Ordering::Relaxed).max(96) as f32) / 96.0;
            let screen = vec2(cw as f32 / ppp, ch as f32 / ppp);
            let events: Vec<egui::Event> = state.events.lock().unwrap_or_else(|e| e.into_inner()).drain(..).collect();
            let mut raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, screen)),
                time: Some(started.elapsed().as_secs_f64()),
                focused: state.focused.load(Ordering::Acquire),
                events,
                ..Default::default()
            };
            raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(ppp);

            app.set_window_chrome(!couch, unsafe { IsZoomed(hwnd) != 0 });
            app.prepare_raw_input(&ctx, &mut raw);
            app.step_logic(&ctx);
            let out = ctx.run_ui(raw, |ui| app.draw_frame(ui));
            let popup_open = egui::Popup::is_any_open(&ctx);
            *state.drag_rect_px.lock().unwrap_or_else(|e| e.into_inner()) =
                if !couch && !state.fullscreen_morphed.load(Ordering::Acquire) && !popup_open && !app.has_modal() {
                    app.titlebar_drag_rect().map(|r| rect_to_px(r, ppp))
                } else {
                    None
                };

            // Apply cursor, clipboard copy, open URL, and viewport commands.
            *state.cursor.lock().unwrap_or_else(|e| e.into_inner()) = out.platform_output.cursor_icon;
            for cmd in &out.platform_output.commands {
                match cmd {
                    OutputCommand::CopyText(s) if !s.is_empty() => write_clipboard_text(hwnd, s),
                    OutputCommand::OpenUrl(u) => open_url(&u.url),
                    _ => {}
                }
            }
            if let Some(vo) = out.viewport_output.get(&egui::ViewportId::ROOT) {
                for vc in &vo.commands {
                    match vc {
                        egui::ViewportCommand::StartDrag => {
                            unsafe {
                                ReleaseCapture();
                                SendMessageW(hwnd, WM_NCLBUTTONDOWN, HTCAPTION as WPARAM, 0);
                            }
                            let mut ev = state.events.lock().unwrap_or_else(|e| e.into_inner());
                            ev.push_back(egui::Event::PointerButton {
                                pos: Pos2::ZERO,
                                button: PointerButton::Primary,
                                pressed: false,
                                modifiers: Modifiers::NONE,
                            });
                            ev.push_back(egui::Event::PointerGone);
                            state.repaint.store(true, Ordering::Release);
                        }
                        egui::ViewportCommand::Maximized(want) => {
                            unsafe { ShowWindow(hwnd, if *want { SW_MAXIMIZE } else { SW_RESTORE }) };
                        }
                        egui::ViewportCommand::Minimized(true) => {
                            ctx.forget_all_images();
                            unsafe { ShowWindow(hwnd, SW_MINIMIZE) };
                        }
                        egui::ViewportCommand::Close => {
                            state.close_requested.store(true, Ordering::Release);
                        }
                        _ => {}
                    }
                }
                next_repaint = if vo.repaint_delay.is_zero() {
                    Some(Instant::now())
                } else if vo.repaint_delay < Duration::from_secs(3600) {
                    Some(Instant::now() + vo.repaint_delay)
                } else {
                    None
                };
            } else {
                next_repaint = None;
            }

            if app.has_pending_inprocess_split() {
                // Skip presenting the click frame (which otherwise races with the
                // immediately-following fullscreen launch handoff): preserve any font-atlas
                // deltas in order and jump straight into `take_inprocess_split()`.
                if let Some(g) = state.gpu.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                    g.queue_underlay_delta(out.textures_delta);
                } else {
                    let mut td = out.textures_delta;
                    td.clear();
                }
                state.repaint.store(true, Ordering::Release);
                next_repaint = Some(Instant::now());
                continue;
            }

            let shapes = ctx.tessellate(out.shapes, ppp);
            if let Some(g) = state.gpu.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                g.set_underlay(Some(EguiLayer { shapes, pixels_per_point: ppp }), out.textures_delta);
            } else {
                let mut td = out.textures_delta;
                td.clear();
            }

            // Refresh window geometry periodically (and keep cursor position synced when moving).
            if !couch && last_place_check.elapsed() >= Duration::from_secs(1) {
                last_place_check = Instant::now();
                app.save_window_place(window_place(hwnd));
            }
        } else {
            // Sleep cleanly with 0% CPU until the next Win32 message or egui repaint timer.
            let wait_ms = match next_repaint {
                Some(t) => t.saturating_duration_since(Instant::now()).as_millis().min(250) as u32,
                None => 250,
            };
            unsafe {
                MsgWaitForMultipleObjects(0, std::ptr::null(), 0, wait_ms.max(1), QS_ALLINPUT);
            }
        }
    }

    crate::host::clear_persistent_shell();
    if !couch && !state.fullscreen_morphed.load(Ordering::Acquire) && let Some(app) = app_slot.as_mut() {
        app.save_window_place(window_place(hwnd));
    }
    let shutdown_gpu = state.gpu.lock().unwrap_or_else(|e| e.into_inner()).take();
    drop(shutdown_gpu);
    let (old_big, old_small) = {
        let mut gi = state.game_icons.lock().unwrap_or_else(|e| e.into_inner());
        let old = *gi;
        *gi = (0, 0);
        old
    };
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        DestroyWindow(hwnd);
        if old_big != 0 {
            DestroyIcon(old_big as HICON);
        }
        if old_small != 0 {
            DestroyIcon(old_small as HICON);
        }
        if !icon_big.is_null() {
            DestroyIcon(icon_big);
        }
        if !icon_small.is_null() {
            DestroyIcon(icon_small);
        }
    }
    let _ = PointCheck(POINT { x: 0, y: 0 });
    Ok(())
}

struct PointCheck(#[allow(dead_code)] POINT);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_window_scales_logical_saved_place_for_high_dpi_and_fixes_tiny_values() {
        let mon = crate::host::MonitorBounds { x: 0, y: 0, width: 3840, height: 2160, dpi: 192 };
        // Fresh launch on 4K @ 200% DPI -> 2560x1600 physical pixels centered, maximized by default.
        let (_, x, y, w, h, max) = compute_initial_window(false, None, mon, 2.0);
        assert_eq!((w, h, max), (2560, 1600, true));
        assert_eq!((x, y), (640, 280));

        // Saved logical 1280x800 on 200% DPI restores to 2560x1600 physical pixels.
        let saved = WindowPlace { x: 100.0, y: 80.0, w: 1280.0, h: 800.0, maximized: false, dpi: Some(192) };
        let (_, _, _, sw, sh, _) = compute_initial_window(false, Some(saved), mon, 2.0);
        assert_eq!((sw, sh), (2560, 1600));

        // Corrupted tiny legacy value (< MIN_W) recovers to full default logical size scaled by DPI.
        let tiny = WindowPlace { x: 50.0, y: 50.0, w: 450.0, h: 280.0, maximized: false, dpi: None };
        let (_, _, _, tw, th, _) = compute_initial_window(false, Some(tiny), mon, 2.0);
        assert_eq!((tw, th), (2560, 1600));
    }

    #[test]
    fn initial_window_restores_mixed_dpi_secondary_monitor() {
        // 4K 200% primary + 1080p 100% secondary.
        let mon0 = crate::host::MonitorBounds { x: 0, y: 0, width: 3840, height: 2160, dpi: 192 };
        let mon1 = crate::host::MonitorBounds { x: 3840, y: 0, width: 1920, height: 1080, dpi: 96 };
        let saved = WindowPlace { x: 3940.0, y: 100.0, w: 1280.0, h: 800.0, maximized: false, dpi: Some(96) };
        let (_, x, y, w, h, max) = compute_initial_window_on(false, Some(saved), &[mon0, mon1], mon0, 2.0);
        assert_eq!((x, y, w, h, max), (3940, 100, 1280, 800, false));

        // Reverse topology: 1080p 100% primary + 4K 200% secondary (saved at physical x=2000 -> wp.x=1000.0, dpi=192).
        let hd = crate::host::MonitorBounds { x: 0, y: 0, width: 1920, height: 1080, dpi: 96 };
        let uhd = crate::host::MonitorBounds { x: 1920, y: 0, width: 3840, height: 2160, dpi: 192 };
        let saved_uhd = WindowPlace { x: 1000.0, y: 100.0, w: 1280.0, h: 800.0, maximized: false, dpi: Some(192) };
        let (_, x2, y2, w2, h2, max2) = compute_initial_window_on(false, Some(saved_uhd), &[hd, uhd], hd, 1.0);
        assert_eq!((x2, y2, w2, h2, max2), (2000, 200, 2560, 1600, false));
    }

    #[test]
    fn persistent_window_morphs_to_session_routes_close_and_restores_cleanly() {
        let state = Arc::new(ShellState::default());
        let class = wide("peerparty-shell-test");
        let title = wide("PeerParty");
        let module = unsafe { GetModuleHandleW(std::ptr::null()) };
        static REG: std::sync::Once = std::sync::Once::new();
        REG.call_once(|| {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wnd_proc),
                hInstance: module,
                lpszClassName: class.as_ptr(),
                ..unsafe { std::mem::zeroed() }
            };
            unsafe { RegisterClassW(&wc) };
        });
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_APPWINDOW,
                class.as_ptr(),
                title.as_ptr(),
                WS_OVERLAPPEDWINDOW,
                100,
                100,
                1000,
                640,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                module,
                Arc::as_ptr(&state) as *const _,
            )
        };
        assert!(!hwnd.is_null());

        let wdata = Box::into_raw(Box::new(WindowData::new(0)));
        let mut morph = MorphParams {
            bounds: crate::host::MonitorBounds { x: 0, y: 0, width: 1280, height: 720, dpi: 96 },
            title: wide("Co-op Adventure"),
            icon_big: std::ptr::null_mut(),
            icon_small: std::ptr::null_mut(),
            wdata,
            hidden: true,
            out_gpu: None,
            accepted: false,
        };
        unsafe {
            SendMessageW(hwnd, WM_APP_MORPH_TO_SESSION, 0, &mut morph as *mut MorphParams as LPARAM);
        }
        assert!(morph.accepted);
        assert_eq!(state.mode.load(Ordering::Acquire), MODE_SESSION);
        let style_in_session = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32;
        assert_eq!(style_in_session & WS_CAPTION, 0, "borderless session style strips caption");
        let mut buf = [0u16; 64];
        let n = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) } as usize;
        assert_eq!(String::from_utf16_lossy(&buf[..n]), "Co-op Adventure");

        // WM_CLOSE in Session mode routes to WindowData (ending only the game session),
        // NOT to ShellState::close_requested (which would exit PeerParty).
        unsafe { SendMessageW(hwnd, WM_CLOSE, 0, 0) };
        assert!(!state.close_requested.load(Ordering::Acquire));

        let mut restore = RestoreParams { gpu: None, keep_fullscreen: false, defer_geometry: false };
        unsafe {
            SendMessageW(hwnd, WM_APP_RESTORE_TO_LAUNCHER, 0, &mut restore as *mut RestoreParams as LPARAM);
            drop(Box::from_raw(wdata));
        }
        assert_eq!(state.mode.load(Ordering::Acquire), MODE_LAUNCHER);
        let style_restored = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32;
        assert_ne!(style_restored & WS_CAPTION, 0, "launcher style restores caption");
        let n2 = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) } as usize;
        assert_eq!(String::from_utf16_lossy(&buf[..n2]), "PeerParty");

        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            DestroyWindow(hwnd);
        }
    }

    #[test]
    fn early_morph_flags_match_restore_when_already_visible() {
        let visible = early_morph_swp_flags(true);
        assert_eq!(visible, SWP_NOZORDER | SWP_FRAMECHANGED | SWP_NOREDRAW | SWP_NOACTIVATE);
        assert_eq!(visible & SWP_SHOWWINDOW, 0);
        let hidden = early_morph_swp_flags(false);
        assert_eq!(hidden, visible | SWP_SHOWWINDOW);

        let (fg_after, fg_flags) = early_morph_swp_target(true, true);
        assert_eq!(fg_after, HWND_TOP);
        assert_eq!(fg_flags, SWP_FRAMECHANGED | SWP_NOREDRAW | SWP_NOACTIVATE);
        let (bg_after, bg_flags) = early_morph_swp_target(true, false);
        assert!(bg_after.is_null());
        assert_eq!(bg_flags, visible);
        let (hid_after, hid_flags) = early_morph_swp_target(false, true);
        assert!(hid_after.is_null());
        assert_eq!(hid_flags, hidden);
    }

    #[test]
    fn clamp_restore_glide_rect_keeps_visible_window_and_rescues_unplugged_monitor() {
        let mon = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        let work = RECT { left: 0, top: 0, right: 1920, bottom: 1040 };

        // Window snapped to Monitor 1's left edge with a 7 px DWM shadow overhang stays exact.
        let snapped = RECT { left: -7, top: 0, right: 993, bottom: 640 };
        let kept = clamp_restore_glide_rect(snapped, mon, work);
        assert_eq!((kept.left, kept.top, kept.right, kept.bottom), (-7, 0, 993, 640));

        // Window from an unplugged Monitor 2 (off-screen to the right) clamps onto Monitor 1's work area.
        let vanished = RECT { left: 2100, top: 100, right: 3100, bottom: 740 };
        let rescued = clamp_restore_glide_rect(vanished, mon, work);
        assert_eq!((rescued.left, rescued.top, rescued.right, rescued.bottom), (920, 100, 1920, 740));

        // Unplugged Monitor 2 window whose 7 px shadow grazed Monitor 1 is still rescued.
        let grazed = RECT { left: 1913, top: 100, right: 2913, bottom: 740 };
        let rescued_grazed = clamp_restore_glide_rect(grazed, mon, work);
        assert_eq!((rescued_grazed.left, rescued_grazed.top, rescued_grazed.right, rescued_grazed.bottom), (920, 100, 1920, 740));

        // Oversized window from an unplugged 4K display shrinks to fit a smaller surviving work area.
        let small_mon = RECT { left: 0, top: 0, right: 1280, bottom: 720 };
        let small_work = RECT { left: 0, top: 0, right: 1280, bottom: 680 };
        let huge = RECT { left: 2000, top: 50, right: 4400, bottom: 1450 };
        let shrunk = clamp_restore_glide_rect(huge, small_mon, small_work);
        assert_eq!((shrunk.left, shrunk.top, shrunk.right, shrunk.bottom), (0, 0, 1280, 680));

        // Negative-coordinate surviving monitor (left of primary) keeps visible windows and rescues vanished ones.
        let left_mon = RECT { left: -1920, top: 0, right: 0, bottom: 1080 };
        let left_work = RECT { left: -1920, top: 0, right: 0, bottom: 1040 };
        let on_left = RECT { left: -1500, top: 80, right: -500, bottom: 720 };
        let kept_left = clamp_restore_glide_rect(on_left, left_mon, left_work);
        assert_eq!((kept_left.left, kept_left.top, kept_left.right, kept_left.bottom), (-1500, 80, -500, 720));
        let off_far_left = RECT { left: -3500, top: 80, right: -2500, bottom: 720 };
        let rescued_left = clamp_restore_glide_rect(off_far_left, left_mon, left_work);
        assert_eq!((rescued_left.left, rescued_left.top, rescued_left.right, rescued_left.bottom), (-1920, 80, -920, 720));

        // Degenerate/inverted work area never panics.
        let bad_work = RECT { left: 100, top: 100, right: 100, bottom: 50 };
        let safe = clamp_restore_glide_rect(vanished, mon, bad_work);
        assert_eq!((safe.left, safe.top, safe.right, safe.bottom), (2100, 100, 3100, 740));
    }
}

/// Converts a `WINDOWPLACEMENT::rcNormalPosition` (workspace coordinates, offset by the
/// primary monitor's work-area origin when a top/left taskbar is docked) to screen coordinates.
fn workspace_rect_to_screen(rc: RECT) -> RECT {
    let hprim = unsafe {
        windows_sys::Win32::Graphics::Gdi::MonitorFromPoint(
            POINT { x: 0, y: 0 },
            windows_sys::Win32::Graphics::Gdi::MONITOR_DEFAULTTOPRIMARY,
        )
    };
    if hprim.is_null() {
        return rc;
    }
    let mut mi: windows_sys::Win32::Graphics::Gdi::MONITORINFO = unsafe { std::mem::zeroed() };
    mi.cbSize = std::mem::size_of::<windows_sys::Win32::Graphics::Gdi::MONITORINFO>() as u32;
    if unsafe { windows_sys::Win32::Graphics::Gdi::GetMonitorInfoW(hprim, &mut mi) } == 0 {
        return rc;
    }
    RECT {
        left: rc.left.saturating_add(mi.rcWork.left),
        top: rc.top.saturating_add(mi.rcWork.top),
        right: rc.right.saturating_add(mi.rcWork.left),
        bottom: rc.bottom.saturating_add(mi.rcWork.top),
    }
}

/// Keeps a windowed restore-glide target on-screen when the launcher's original
/// monitor was unplugged mid-session, while leaving windows still substantially
/// visible on a surviving monitor untouched (preserving 7 px DWM shadow overhangs).
fn clamp_restore_glide_rect(dst: RECT, monitor: RECT, work: RECT) -> RECT {
    if work.right <= work.left || work.bottom <= work.top {
        return dst;
    }
    let w = dst.right.saturating_sub(dst.left).max(1);
    let h = dst.bottom.saturating_sub(dst.top).max(1);
    let inter_w = dst.right.min(monitor.right).saturating_sub(dst.left.max(monitor.left)).max(0);
    let inter_h = dst.bottom.min(monitor.bottom).saturating_sub(dst.top.max(monitor.top)).max(0);
    let min_w = (w / 4).clamp(1, 120);
    let min_h = (h / 4).clamp(1, 80);
    if inter_w >= min_w && inter_h >= min_h {
        return dst;
    }
    let work_w = work.right.saturating_sub(work.left).max(1);
    let work_h = work.bottom.saturating_sub(work.top).max(1);
    let cw = w.min(work_w);
    let ch = h.min(work_h);
    let left = dst.left.clamp(work.left, work.right.saturating_sub(cw).max(work.left));
    let top = dst.top.clamp(work.top, work.bottom.saturating_sub(ch).max(work.top));
    RECT { left, top, right: left.saturating_add(cw), bottom: top.saturating_add(ch) }
}

fn clamp_glide_target_to_surviving_monitor(dst: RECT) -> RECT {
    let hmon = unsafe { windows_sys::Win32::Graphics::Gdi::MonitorFromRect(&dst, windows_sys::Win32::Graphics::Gdi::MONITOR_DEFAULTTONEAREST) };
    if hmon.is_null() {
        return dst;
    }
    let mut mi: windows_sys::Win32::Graphics::Gdi::MONITORINFO = unsafe { std::mem::zeroed() };
    mi.cbSize = std::mem::size_of::<windows_sys::Win32::Graphics::Gdi::MONITORINFO>() as u32;
    if unsafe { windows_sys::Win32::Graphics::Gdi::GetMonitorInfoW(hmon, &mut mi) } == 0 {
        return dst;
    }
    clamp_restore_glide_rect(dst, mi.rcMonitor, mi.rcWork)
}

/// `SetWindowPos` flags for the early fullscreen morph: match `finish_window_restore`
/// when the window is already visible, only adding `SWP_SHOWWINDOW` if not yet visible.
fn early_morph_swp_flags(already_visible: bool) -> SET_WINDOW_POS_FLAGS {
    let base = SWP_NOZORDER | SWP_FRAMECHANGED | SWP_NOREDRAW | SWP_NOACTIVATE;
    if already_visible { base } else { base | SWP_SHOWWINDOW }
}

/// `SetWindowPos` `(hWndInsertAfter, flags)` for the early fullscreen morph. When the
/// window is already visible and in the foreground, placing at `HWND_TOP` (clearing
/// `SWP_NOZORDER`) prompts Windows Shell to demote the taskbar synchronously on the same
/// composition pass instead of a frame later.
fn early_morph_swp_target(already_visible: bool, is_foreground: bool) -> (HWND, SET_WINDOW_POS_FLAGS) {
    let flags = early_morph_swp_flags(already_visible);
    if already_visible && is_foreground {
        (HWND_TOP, flags & !SWP_NOZORDER)
    } else {
        (std::ptr::null_mut(), flags)
    }
}
