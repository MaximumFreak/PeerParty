//! Native Win32 + Direct3D 11 Unified GPU Shell for PeerParty on Windows.
//!
//! Renders PeerParty's unified `App` directly through `host::gpu::Gpu` + `gpu_egui::D3d11Egui`
//! (System32 D3D11/DXGI/D3DCompiler — zero OpenGL/WGL/eframe windowing overhead, native SDR
//! and HDR scRGB support, 0% idle GPU/CPU usage). Split-screen launches run in-process with
//! immediate cover-art RAM eviction (`ctx.forget_all_images()`) and seamless return to the
//! Library when the session ends.

#![cfg(windows)]

use peerparty_core::sync::Mutex;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, Ordering};
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::{
    self, CursorIcon, Modifiers, OutputCommand, PointerButton, Pos2, Rect, pos2, vec2,
};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{ScreenToClient, ValidateRect};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, GetKeyState, ReleaseCapture, VK_CONTROL, VK_MENU, VK_SHIFT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::host::compositor::win::{COMPOSITOR_STYLE, WindowData};
use crate::host::gpu::Gpu;
use crate::host::gpu_egui::EguiLayer;
use crate::platform;
use crate::t;
use crate::ui::store::{Settings, WindowPlace};
use crate::ui::{App, covers, theme};

mod dwm;
mod morph;
mod session;
#[cfg(test)]
mod tests;
mod wnd_proc;

pub(crate) use crate::host::shell_ui::vk_to_key as vk_to_egui_key;
use dwm::*;
pub(crate) use dwm::{open_url, read_clipboard_text, write_clipboard_text};
use morph::*;
pub(crate) use morph::{
    MorphParams, RestoreParams, finish_session_morph_transition, launch_elapsed_ms,
};
use session::{
    ActiveSession, SessionEnv, draw_launching_frame, finish_inprocess_session, poll_session_done,
    start_inprocess_session,
};
use wnd_proc::wnd_proc;

pub(crate) const WM_APP_REPAINT: u32 = WM_APP + 101;
pub(crate) const WM_APP_MORPH_TO_SESSION: u32 = WM_APP + 102;
pub(crate) const WM_APP_RESTORE_TO_LAUNCHER: u32 = WM_APP + 103;
pub(crate) const WM_APP_UPDATE_CURSOR: u32 = WM_APP + 104;

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ShellMode {
    Launcher = 0,
    Session = 1,
}

impl ShellMode {
    fn from_u8(v: u8) -> ShellMode {
        match v {
            1 => ShellMode::Session,
            _ => ShellMode::Launcher,
        }
    }
}

pub(super) const CF_UNICODETEXT: u32 = 13;
pub(super) const WM_MOUSELEAVE: u32 = 0x02A3;
pub(super) const MIN_W: i32 = 900;
pub(super) const MIN_H: i32 = 560;

/// One-shot cross-thread latch (`raise` / `take` / `clear`) distinguishing edge-triggered
/// signals from persistent state flags.
#[derive(Default)]
pub(super) struct AtomicSignal(AtomicBool);

impl AtomicSignal {
    pub(super) fn raise(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub(super) fn set(&self, on: bool) {
        self.0.store(on, Ordering::Release);
    }

    pub(super) fn clear(&self) {
        self.0.store(false, Ordering::Release);
    }

    pub(super) fn is_raised(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    pub(super) fn take(&self) -> bool {
        self.0.swap(false, Ordering::AcqRel)
    }
}

pub(super) struct ShellState {
    pub(super) events: Mutex<VecDeque<egui::Event>>,
    pub(super) resized: AtomicBool,
    pub(super) repaint: AtomicBool,
    pub(super) focused: AtomicBool,
    pub(super) close_requested: AtomicBool,
    pub(super) cursor: Mutex<CursorIcon>,
    pub(super) dpi: std::sync::atomic::AtomicU32,
    /// Non-zero IEEE-754 bits of `launching_ppp` while `draw_launching_shell` is active so
    /// Win32 pointer coordinates match `egui`'s scaled coordinate space.
    pub(super) launching_ppp_bits: std::sync::atomic::AtomicU32,
    pub(super) surrogate: Mutex<Option<u16>>,
    pub(super) mode: AtomicU8,
    pub(super) session_wdata: AtomicPtr<WindowData>,
    pub(super) gpu: Mutex<Option<Gpu>>,
    pub(super) saved_wp: Mutex<Option<WINDOWPLACEMENT>>,
    pub(super) saved_screen_rect: Mutex<Option<RECT>>,
    pub(super) couch: AtomicBool,
    /// Window currently has borderless fullscreen session geometry. Intentionally overlaps
    /// with `restoring_placement` during deferred post-session geometry glides.
    pub(super) fullscreen_morphed: AtomicBool,
    /// One-shot signal raised on session morph so the UI loop evicts cached cover textures.
    pub(super) underlay_evicted: AtomicSignal,
    /// Suppresses `WM_WINDOWPOSCHANGED` placement saves while restoring desktop geometry.
    pub(super) restoring_placement: AtomicBool,
    /// One-shot latch raised when a session restores to windowed launcher mode.
    pub(super) session_restored: AtomicSignal,
    pub(super) pointer_in_client: AtomicBool,
    pub(super) drag_rect_px: Mutex<Option<RECT>>,
    pub(super) peerparty_icons: Mutex<(usize, usize)>,
    pub(super) game_icons: Mutex<(usize, usize)>,
}

impl ShellState {
    pub(super) fn mode(&self) -> ShellMode {
        ShellMode::from_u8(self.mode.load(Ordering::Acquire))
    }

    pub(super) fn set_mode(&self, mode: ShellMode) {
        self.mode.store(mode as u8, Ordering::Release);
    }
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
            mode: AtomicU8::new(ShellMode::Launcher as u8),
            session_wdata: AtomicPtr::new(std::ptr::null_mut()),
            gpu: Mutex::new(None),
            saved_wp: Mutex::new(None),
            saved_screen_rect: Mutex::new(None),
            couch: AtomicBool::new(false),
            fullscreen_morphed: AtomicBool::new(false),
            underlay_evicted: AtomicSignal::default(),
            restoring_placement: AtomicBool::new(false),
            session_restored: AtomicSignal::default(),
            pointer_in_client: AtomicBool::new(false),
            drag_rect_px: Mutex::new(None),
            peerparty_icons: Mutex::new((0, 0)),
            game_icons: Mutex::new((0, 0)),
        }
    }
}

pub(super) fn make_egui_context(hwnd: HWND) -> egui::Context {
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
        let mut d = DELAYED_REPAINT.lock();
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
pub(super) static DELAYED_REPAINT: Mutex<Option<Instant>> = Mutex::new(None);

pub(super) fn want_couch_fullscreen() -> bool {
    if let Ok(v) = std::env::var(peerparty_protocol::env::COUCH) {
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

/// Pumps all currently queued Win32 messages on the shell thread.
pub(super) fn pump_win32_messages(state: &ShellState) {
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
}

/// Computes the `MsgWaitForMultipleObjects` timeout in milliseconds for an idle launcher frame.
pub(super) fn compute_idle_wait_ms(next_repaint: Option<Instant>, now: Instant) -> u32 {
    let wait_ms = match next_repaint {
        Some(t) => t.saturating_duration_since(now).as_millis().min(250) as u32,
        None => 250,
    };
    wait_ms.max(1)
}

/// Registers the shell window class, creates and shows the persistent Win32 shell window.
fn create_shell_window(
    state: &Arc<ShellState>,
    couch: bool,
    saved_window: Option<WindowPlace>,
) -> Result<(HWND, HICON, HICON), String> {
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

    state.couch.store(couch, Ordering::Release);
    *state.peerparty_icons.lock() = (icon_big as usize, icon_small as usize);
    let mon = crate::host::primary_monitor_bounds();
    let sys_dpi = unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForSystem() }.max(96);
    state.dpi.store(sys_dpi, Ordering::Release);
    let sys_scale = sys_dpi as f32 / 96.0;
    let monitors = crate::host::MonitorBounds::all();
    let (style, x, y, w, h, maximize) =
        compute_initial_window_on(couch, saved_window, &monitors, mon, sys_scale);
    crate::launch::shell_note(&format!(
        "startup: couch={couch} primary={}x{} at ({},{}) mon_dpi={} sys_dpi={} saved={:?} -> create {}x{} at ({},{}) max={maximize}",
        mon.width, mon.height, mon.x, mon.y, mon.dpi, sys_dpi, saved_window, w, h, x, y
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
            Arc::as_ptr(state) as *const _,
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
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED,
            );
        }
        ShowWindow(
            hwnd,
            if maximize {
                SW_SHOWMAXIMIZED
            } else {
                SW_SHOWNORMAL
            },
        );
        windows_sys::Win32::Graphics::Gdi::UpdateWindow(hwnd);
    }
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    state.dpi.store(dpi, Ordering::Release);
    let (cw0, ch0) = client_size(hwnd);
    crate::launch::shell_note(&format!(
        "window created: hwnd={:#x} dpi={dpi} client={cw0}x{ch0}",
        hwnd as usize
    ));
    Ok((hwnd, icon_big, icon_small))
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
    let couch = want_couch_fullscreen();
    let (hwnd, icon_big, icon_small) = create_shell_window(&state, couch, settings.window)?;

    let mut ctx = make_egui_context(hwnd);
    let mut app_slot = Some(Box::new(App::new(ctx.clone(), settings)));
    if let Some(app) = app_slot.as_mut() {
        app.enable_inprocess_split();
        if moved {
            app.say(
                t!(
                    "settings.portable_moved",
                    folder = platform::data_dir().display()
                ),
                true,
            );
        }
    }

    let initial_gpu = Gpu::start(hwnd).ok_or_else(|| {
        crate::launch::shell_note("error: Gpu::start failed at shell startup");
        "failed to initialize Direct3D 11 compositor shell".to_string()
    })?;
    initial_gpu.set_transparency(false);
    *state.gpu.lock() = Some(initial_gpu);
    crate::launch::shell_note("d3d11 shell swap chain ready");

    let env = SessionEnv {
        hwnd,
        state: &state,
        started: Instant::now(),
        couch,
    };
    let mut next_repaint: Option<Instant> = Some(Instant::now());
    let mut last_place_check = Instant::now();
    let mut active_session: Option<ActiveSession> = None;

    loop {
        pump_win32_messages(&state);
        if state.close_requested.load(Ordering::Acquire) {
            if active_session.is_some() {
                // Ask the running session to close and stay in the loop until its thread
                // finishes cleanly so we never destroy `hwnd` underneath a live session.
                crate::host::close_session();
            } else {
                break;
            }
        }

        if active_session.is_none()
            && let Some(launch) = app_slot.as_mut().and_then(|a| a.take_inprocess_split())
        {
            active_session = start_inprocess_session(&env, &ctx, &mut app_slot, launch);
            state.repaint.store(true, Ordering::Release);
            next_repaint = Some(Instant::now());
        }

        if let Some(sess) = active_session.as_mut() {
            let in_session = state.mode() == ShellMode::Session;
            if let Some(outcome) = poll_session_done(sess) {
                let Some(sess) = active_session.take() else {
                    continue;
                };
                if finish_inprocess_session(&env, &mut ctx, &mut app_slot, sess, outcome) {
                    break;
                }
                next_repaint = Some(Instant::now());
                continue;
            }

            if in_session || state.session_restored.is_raised() || unsafe { IsIconic(hwnd) } != 0 {
                // `HostWindow` owns `Gpu` and renders live gameplay on the compositor thread,
                // the session is draining after `WM_APP_RESTORE_TO_LAUNCHER` (do not flash
                // `draw_launching_shell`), or the window is minimized.
                let wait_ms = if in_session { 100 } else { 16 };
                unsafe {
                    MsgWaitForMultipleObjects(0, std::ptr::null(), 0, wait_ms, QS_ALLINPUT);
                }
                continue;
            }

            draw_launching_frame(&env, &mut ctx, sess);
            unsafe {
                MsgWaitForMultipleObjects(0, std::ptr::null(), 0, 16, QS_ALLINPUT);
            }
            continue;
        }

        let Some(app) = app_slot.as_mut() else {
            break;
        };

        if let Some(at) = DELAYED_REPAINT.lock().take() {
            next_repaint = Some(next_repaint.map_or(at, |t| t.min(at)));
        }
        let due = next_repaint.is_some_and(|t| Instant::now() >= t);
        let need_paint = state.repaint.swap(false, Ordering::AcqRel)
            || state.resized.swap(false, Ordering::AcqRel)
            || due;
        if need_paint && unsafe { IsIconic(hwnd) } == 0 {
            next_repaint = paint_launcher_frame(&env, &ctx, app, &mut last_place_check);
        } else {
            // Sleep cleanly with 0% CPU until the next Win32 message or egui repaint timer.
            let wait_ms = compute_idle_wait_ms(next_repaint, Instant::now());
            unsafe {
                MsgWaitForMultipleObjects(0, std::ptr::null(), 0, wait_ms, QS_ALLINPUT);
            }
        }
    }

    shutdown_shell_window(hwnd, &state, &mut app_slot, couch, icon_big, icon_small);
    let _ = PointCheck(POINT { x: 0, y: 0 });
    Ok(())
}

/// Runs one launcher UI frame, applies cursor/clipboard/viewport commands, submits shapes
/// to D3D11, and returns the next scheduled repaint deadline.
fn paint_launcher_frame(
    env: &SessionEnv<'_>,
    ctx: &egui::Context,
    app: &mut App,
    last_place_check: &mut Instant,
) -> Option<Instant> {
    let (cw, ch) = client_size(env.hwnd);
    let ppp = (env.state.dpi.load(Ordering::Relaxed).max(96) as f32) / 96.0;
    let screen = vec2(cw as f32 / ppp, ch as f32 / ppp);
    let events: Vec<egui::Event> = env.state.events.lock().drain(..).collect();
    let mut raw = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, screen)),
        time: Some(env.started.elapsed().as_secs_f64()),
        focused: env.state.focused.load(Ordering::Acquire),
        events,
        ..Default::default()
    };
    raw.viewports
        .entry(egui::ViewportId::ROOT)
        .or_default()
        .native_pixels_per_point = Some(ppp);

    app.set_window_chrome(!env.couch, unsafe { IsZoomed(env.hwnd) != 0 });
    app.prepare_raw_input(ctx, &mut raw);
    app.step_logic(ctx);
    let out = ctx.run_ui(raw, |ui| app.draw_frame(ui));
    let popup_open = egui::Popup::is_any_open(ctx);
    *env.state.drag_rect_px.lock() = if !env.couch
        && !env.state.fullscreen_morphed.load(Ordering::Acquire)
        && !popup_open
        && !app.has_modal()
    {
        app.titlebar_drag_rect().map(|r| rect_to_px(r, ppp))
    } else {
        None
    };

    let next_repaint = apply_platform_and_viewport_outputs(env.hwnd, env.state, ctx, &out);

    if app.has_pending_inprocess_split() {
        // Skip presenting the click frame (which otherwise races with the
        // immediately-following fullscreen launch handoff): preserve any font-atlas
        // deltas in order and jump straight into `take_inprocess_split()`.
        if let Some(g) = env.state.gpu.lock().as_ref() {
            g.queue_underlay_delta(out.textures_delta);
        } else {
            let mut td = out.textures_delta;
            td.clear();
        }
        env.state.repaint.store(true, Ordering::Release);
        return Some(Instant::now());
    }

    let shapes = ctx.tessellate(out.shapes, ppp);
    if let Some(g) = env.state.gpu.lock().as_ref() {
        g.set_underlay(
            Some(EguiLayer {
                shapes,
                pixels_per_point: ppp,
            }),
            out.textures_delta,
        );
    } else {
        let mut td = out.textures_delta;
        td.clear();
    }

    // Refresh window geometry periodically (and keep cursor position synced when moving).
    if !env.couch && last_place_check.elapsed() >= Duration::from_secs(1) {
        *last_place_check = Instant::now();
        app.save_window_place(window_place(env.hwnd));
    }
    next_repaint
}

fn apply_platform_and_viewport_outputs(
    hwnd: HWND,
    state: &ShellState,
    ctx: &egui::Context,
    out: &egui::FullOutput,
) -> Option<Instant> {
    *state.cursor.lock() = out.platform_output.cursor_icon;
    for cmd in &out.platform_output.commands {
        match cmd {
            OutputCommand::CopyText(s) if !s.is_empty() => write_clipboard_text(hwnd, s),
            OutputCommand::OpenUrl(u) => open_url(&u.url),
            _ => {}
        }
    }
    let vo = out.viewport_output.get(&egui::ViewportId::ROOT)?;
    for vc in &vo.commands {
        match vc {
            egui::ViewportCommand::StartDrag => {
                unsafe {
                    ReleaseCapture();
                    SendMessageW(hwnd, WM_NCLBUTTONDOWN, HTCAPTION as WPARAM, 0);
                }
                let mut ev = state.events.lock();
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
    if vo.repaint_delay.is_zero() {
        Some(Instant::now())
    } else if vo.repaint_delay < Duration::from_secs(3600) {
        Some(Instant::now() + vo.repaint_delay)
    } else {
        None
    }
}

fn shutdown_shell_window(
    hwnd: HWND,
    state: &ShellState,
    app_slot: &mut Option<Box<App>>,
    couch: bool,
    icon_big: HICON,
    icon_small: HICON,
) {
    crate::host::clear_persistent_shell();
    if !couch
        && !state.fullscreen_morphed.load(Ordering::Acquire)
        && let Some(app) = app_slot.as_mut()
    {
        app.save_window_place(window_place(hwnd));
    }
    let shutdown_gpu = state.gpu.lock().take();
    drop(shutdown_gpu);
    let (old_big, old_small) = {
        let mut gi = state.game_icons.lock();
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
}

struct PointCheck(#[allow(dead_code)] POINT);
