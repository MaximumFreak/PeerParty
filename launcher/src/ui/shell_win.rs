//! Native Win32 + Direct3D 11 Unified GPU Shell for PeerParty on Windows.
//!
//! Renders PeerParty's unified `App` directly through `host::gpu::Gpu` + `gpu_egui::D3d11Egui`
//! (System32 D3D11/DXGI/D3DCompiler — zero OpenGL/WGL/eframe windowing overhead, native SDR
//! and HDR scRGB support, 0% idle GPU/CPU usage). Split-screen launches run in-process with
//! immediate cover-art RAM eviction (`ctx.forget_all_images()`) and seamless return to the
//! Library when the session ends.

#![cfg(windows)]

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, CursorIcon, Key, Modifiers, OutputCommand, PointerButton, Pos2, Rect, pos2, vec2};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{BLACK_BRUSH, GetStockObject, HBRUSH};
use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_MENU, VK_SHIFT};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::host::gpu::Gpu;
use crate::host::gpu_egui::EguiLayer;
use crate::platform;
use crate::t;
use crate::ui::store::{Settings, WindowPlace};
use crate::ui::{App, covers, theme};

pub(crate) const WM_APP_REPAINT: u32 = WM_APP + 101;
const CF_UNICODETEXT: u32 = 13;
const MIN_W: i32 = 900;
const MIN_H: i32 = 560;

struct ShellState {
    events: Mutex<VecDeque<egui::Event>>,
    resized: AtomicBool,
    repaint: AtomicBool,
    focused: AtomicBool,
    close_requested: AtomicBool,
    cursor: Mutex<CursorIcon>,
    dpi: std::sync::atomic::AtomicU32,
    surrogate: Mutex<Option<u16>>,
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
            surrogate: Mutex::new(None),
        }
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
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96) as f32;
    let scale = dpi / 96.0;
    // Clamp in logical points AFTER dividing by DPI scale so high-DPI monitors never
    // shrink saved dimensions below MIN_W x MIN_H logical points.
    let w = ((r.right - r.left) as f32 / scale).max(MIN_W as f32);
    let h = ((r.bottom - r.top) as f32 / scale).max(MIN_H as f32);
    Some(WindowPlace { x: r.left as f32 / scale, y: r.top as f32 / scale, w, h, maximized })
}

fn make_egui_context(hwnd: HWND) -> egui::Context {
    let ctx = egui::Context::default();
    covers::install(&ctx);
    theme::install_fonts(&ctx);
    theme::apply(&ctx);
    let hwnd_raw = hwnd as usize;
    ctx.set_request_repaint_callback(move |_| {
        unsafe { PostMessageW(hwnd_raw as HWND, WM_APP_REPAINT, 0, 0) };
    });
    ctx
}

/// Computes initial physical window `(style, x, y, w, h, maximize)` from saved logical
/// `WindowPlace` (or comfortable 1280x800 logical default scaled by monitor DPI).
fn compute_initial_window(couch: bool, saved: Option<WindowPlace>, mon: crate::host::MonitorBounds, sys_scale: f32) -> (u32, i32, i32, i32, i32, bool) {
    let mon_scale = (mon.dpi.max(96) as f32) / 96.0;
    let scale = sys_scale.max(mon_scale).max(1.0);
    if couch {
        return (WS_POPUP | WS_CLIPCHILDREN, mon.x, mon.y, mon.width as i32, mon.height as i32, false);
    }
    let default_w = ((1280.0 * mon_scale).round() as i32).min((mon.width as i32 - 40).max(MIN_W));
    let default_h = ((800.0 * mon_scale).round() as i32).min((mon.height as i32 - 60).max(MIN_H));
    if let Some(wp) = saved {
        // Saved dimensions are logical points (`window_place` / `platform::on_screen`).
        // Guard against legacy tiny values (e.g. saved before DPI scaling was applied).
        let logical_w = if wp.w < MIN_W as f32 { 1280.0 } else { wp.w };
        let logical_h = if wp.h < MIN_H as f32 { 800.0 } else { wp.h };
        let phys_w = (logical_w * scale).round().max(MIN_W as f32 * scale) as i32;
        let phys_h = (logical_h * scale).round().max(MIN_H as f32 * scale) as i32;
        let on = platform::on_screen(wp.x + logical_w / 2.0, wp.y + 12.0);
        let (x, y) = if on {
            ((wp.x * scale).round() as i32, (wp.y * scale).round() as i32)
        } else {
            (mon.x + (mon.width as i32 - phys_w) / 2, mon.y + (mon.height as i32 - phys_h) / 2)
        };
        (WS_OVERLAPPEDWINDOW, x, y, phys_w, phys_h, wp.maximized)
    } else {
        let wx = mon.x + (mon.width as i32 - default_w) / 2;
        let wy = mon.y + (mon.height as i32 - default_h) / 2;
        (WS_OVERLAPPEDWINDOW, wx, wy, default_w, default_h, false)
    }
}

fn set_dark_titlebar(hwnd: HWND) {
    let dll = wide("dwmapi.dll");
    let h = unsafe { LoadLibraryExW(dll.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if h.is_null() {
        return;
    }
    type SetAttr = unsafe extern "system" fn(HWND, u32, *const i32, u32) -> i32;
    if let Some(p) = unsafe { GetProcAddress(h, c"DwmSetWindowAttribute".as_ptr().cast()) } {
        let f: SetAttr = unsafe { std::mem::transmute(p) };
        let dark = 1i32;
        // DWMWA_USE_IMMERSIVE_DARK_MODE (20 on Win10 2004+/Win11, 19 on older Win10).
        unsafe {
            let _ = f(hwnd, 20, &dark, 4);
            let _ = f(hwnd, 19, &dark, 4);
        }
    }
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
    let ppp = (st.dpi.load(Ordering::Relaxed).max(96) as f32) / 96.0;
    let push = |ev: egui::Event| {
        st.events.lock().unwrap_or_else(|e| e.into_inner()).push_back(ev);
        st.repaint.store(true, Ordering::Release);
    };

    match msg {
        WM_APP_REPAINT => {
            st.repaint.store(true, Ordering::Release);
            0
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
            let r = unsafe { &*(lp as *const RECT) };
            unsafe {
                SetWindowPos(hwnd, std::ptr::null_mut(), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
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
            push(egui::Event::PointerMoved(lparam_pos(lp, ppp)));
            0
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
                unit: egui::MouseWheelUnit::Line,
                delta: vec2(0.0, delta * 3.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: current_modifiers(),
            });
            0
        }
        WM_MOUSEHWHEEL => {
            let delta = ((wp >> 16) as u16 as i16) as f32 / 120.0;
            push(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: vec2(-delta * 3.0, 0.0),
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
            hbrBackground: unsafe { GetStockObject(BLACK_BRUSH) } as HBRUSH,
            lpszClassName: class.as_ptr(),
            ..unsafe { std::mem::zeroed() }
        };
        unsafe { RegisterClassW(&wc) };
    });

    let couch = want_couch_fullscreen();
    let mon = crate::host::primary_monitor_bounds();
    let sys_dpi = unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForSystem() }.max(96);
    state.dpi.store(sys_dpi, Ordering::Release);
    let sys_scale = sys_dpi as f32 / 96.0;
    let (style, x, y, w, h, maximize) = compute_initial_window(couch, settings.window, mon, sys_scale);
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
    unsafe {
        SendMessageW(hwnd, WM_SETICON, ICON_BIG as WPARAM, icon_big as LPARAM);
        SendMessageW(hwnd, WM_SETICON, ICON_SMALL as WPARAM, icon_small as LPARAM);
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

    let mut gpu = Some(Gpu::start(hwnd).ok_or_else(|| {
        crate::launch::shell_note("error: Gpu::start failed at shell startup");
        "failed to initialize Direct3D 11 compositor shell".to_string()
    })?);
    if let Some(g) = gpu.as_ref() {
        g.set_transparency(false);
    }
    crate::launch::shell_note("d3d11 shell swap chain ready");

    let started = Instant::now();
    let mut next_repaint: Option<Instant> = Some(Instant::now());
    let mut last_place_check = Instant::now();

    struct ActiveSession {
        name: String,
        split_players: u8,
        was_maximized: bool,
        started: Instant,
        hidden: bool,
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

        // Start a split-screen session on a dedicated thread so this window stays visible
        // and smoothly transitions straight into the Launching `Session` tab with zero vanish.
        if active_session.is_none()
            && let Some((key, name, args, split_players)) = app_slot.as_mut().and_then(|a| a.take_inprocess_split())
        {
            let was_maximized = unsafe { IsZoomed(hwnd) } != 0;
            crate::launch::shell_note(&format!("in-process split-screen start: players={split_players} was_maximized={was_maximized}"));
            ctx.forget_all_images();
            if let Some(mut app) = app_slot.take() {
                app.save_window_place(window_place(hwnd));
                app.clear_cached_textures();
                crate::host::stash_launcher_app(app);
            }
            crate::host::set_unified_shell_mode(true);
            crate::host::arm_compositor_handoff(hwnd as usize);
            let (tx, rx) = std::sync::mpsc::channel();
            let hwnd_raw = hwnd as usize;
            let t_name = name.clone();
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
                                "in-process split->split switch: launching {} ({}P) directly without showing desktop window",
                                req.name, req.split_players
                            ));
                            cur_key = req.key;
                            cur_name = req.name;
                            cur_args = req.args;
                            cur_players = req.split_players;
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
                        name,
                        split_players,
                        was_maximized,
                        started: Instant::now(),
                        hidden: false,
                        done_rx: rx,
                        join: Some(handle),
                    });
                }
                Err(e) => {
                    crate::host::set_unified_shell_mode(false);
                    crate::host::clear_compositor_handoff();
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

        // Advance active in-process split-screen session handoff & completion.
        if let Some(sess) = active_session.as_mut() {
            // Once CompositorWindow has presented its first Session tab frame on top, drop
            // our D3D11 device and hide this window cleanly behind it (zero vanish/flash).
            if !sess.hidden && crate::host::is_compositor_ready() {
                crate::host::clear_compositor_handoff();
                if let Some(g) = gpu.take() {
                    g.set_underlay(None, egui::TexturesDelta::default());
                    drop(g);
                }
                unsafe { ShowWindow(hwnd, SW_HIDE) };
                sess.hidden = true;
                crate::launch::shell_note("compositor handoff complete: launcher window hidden seamlessly behind live Session tab");
            }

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
                crate::host::clear_compositor_handoff();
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
                let (key, name, split_players, res, pending_non_split_switch) = match outcome {
                    Ok(v) => v,
                    Err(()) => (String::new(), sess.name.clone(), sess.split_players, Err("session thread exited unexpectedly".into()), None),
                };
                crate::launch::shell_note(&format!(
                    "in-process split-screen ended: result={res:?} hidden={} switch={}",
                    sess.hidden,
                    pending_non_split_switch.as_ref().map_or("none", |r| r.name.as_str())
                ));
                if sess.hidden {
                    let dpi_now = unsafe { GetDpiForWindow(hwnd) }.max(96);
                    state.dpi.store(dpi_now, Ordering::Release);
                    ctx = make_egui_context(hwnd);
                    app.reset_gpu_context(ctx.clone());
                    if let Some(new_gpu) = Gpu::start(hwnd) {
                        new_gpu.set_transparency(false);
                        // Pre-render one complete Library frame and wait for Present() BEFORE
                        // showing hwnd so the restored window appears painted with zero flash.
                        app.on_inprocess_split_ended(&key, &name, split_players, res);
                        if let Some(req) = pending_non_split_switch {
                            app.queue_inprocess_switch(req);
                        }
                        let (cw, ch) = client_size(hwnd);
                        let ppp = dpi_now as f32 / 96.0;
                        let screen = vec2(cw as f32 / ppp, ch as f32 / ppp);
                        let mut raw = egui::RawInput {
                            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, screen)),
                            time: Some(started.elapsed().as_secs_f64()),
                            focused: true,
                            ..Default::default()
                        };
                        raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(ppp);
                        app.step_logic(&ctx);
                        let out = ctx.run_ui(raw, |ui| app.draw_frame(ui));
                        let shapes = ctx.tessellate(out.shapes, ppp);
                        let before_present = new_gpu.present_seq();
                        new_gpu.set_underlay(Some(EguiLayer { shapes, pixels_per_point: ppp }), out.textures_delta);
                        new_gpu.wait_for_present(before_present, Duration::from_millis(150));
                        gpu = Some(new_gpu);
                        unsafe {
                            ShowWindow(hwnd, if sess.was_maximized { SW_SHOWMAXIMIZED } else { SW_SHOW });
                            SetForegroundWindow(hwnd);
                        }
                        crate::launch::shell_note(&format!("d3d11 shell restored seamlessly after session: dpi={dpi_now}"));
                    } else {
                        crate::launch::shell_note("error: Gpu::start failed after session exit");
                        app_slot = Some(app);
                        break;
                    }
                } else {
                    // Launch failed or was cancelled before compositor opened: window never hid.
                    app.reset_gpu_context(ctx.clone());
                    app.on_inprocess_split_ended(&key, &name, split_players, res);
                    if let Some(req) = pending_non_split_switch {
                        app.queue_inprocess_switch(req);
                    }
                }
                app_slot = Some(app);
                state.resized.store(true, Ordering::Release);
                state.repaint.store(true, Ordering::Release);
                next_repaint = Some(Instant::now());
                continue;
            }

            if sess.hidden || unsafe { IsIconic(hwnd) } != 0 {
                // Compositor is live or window is minimized: sleep with 0% CPU.
                unsafe {
                    MsgWaitForMultipleObjects(0, std::ptr::null(), 0, 100, QS_ALLINPUT);
                }
                continue;
            }

            // Still booting before compositor's first frame: render the animated Launching
            // `Session` tab at 60 FPS so the window feels alive and unified!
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
            let elapsed = sess.started.elapsed().as_secs_f32();
            let mut cancel = false;
            let out = ctx.run_ui(raw, |ui| {
                cancel = crate::ui::shell_chrome::draw_launching_shell(ui, screen, &sess.name, usize::from(sess.split_players), elapsed);
            });
            *state.cursor.lock().unwrap_or_else(|e| e.into_inner()) = out.platform_output.cursor_icon;
            if cancel {
                crate::host::close_session();
            }
            let shapes = ctx.tessellate(out.shapes, ppp);
            if let Some(g) = gpu.as_ref() {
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

            app.prepare_raw_input(&ctx, &mut raw);
            app.step_logic(&ctx);
            let out = ctx.run_ui(raw, |ui| app.draw_frame(ui));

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

            let shapes = ctx.tessellate(out.shapes, ppp);
            if let Some(g) = gpu.as_ref() {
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

    crate::host::clear_compositor_handoff();
    if !couch && let Some(app) = app_slot.as_mut() {
        app.save_window_place(window_place(hwnd));
    }
    drop(gpu.take());
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        DestroyWindow(hwnd);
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
        // Fresh launch on 4K @ 200% DPI -> 2560x1600 physical pixels centered.
        let (_, x, y, w, h, max) = compute_initial_window(false, None, mon, 2.0);
        assert_eq!((w, h, max), (2560, 1600, false));
        assert_eq!((x, y), (640, 280));

        // Saved logical 1280x800 on 200% DPI restores to 2560x1600 physical pixels.
        let saved = WindowPlace { x: 100.0, y: 80.0, w: 1280.0, h: 800.0, maximized: false };
        let (_, _, _, sw, sh, _) = compute_initial_window(false, Some(saved), mon, 2.0);
        assert_eq!((sw, sh), (2560, 1600));

        // Corrupted tiny legacy value (< MIN_W) recovers to full default logical size scaled by DPI.
        let tiny = WindowPlace { x: 50.0, y: 50.0, w: 450.0, h: 280.0, maximized: false };
        let (_, _, _, tw, th, _) = compute_initial_window(false, Some(tiny), mon, 2.0);
        assert_eq!((tw, th), (2560, 1600));
    }
}
