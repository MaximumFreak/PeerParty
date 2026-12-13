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
    *state.peerparty_icons.lock() = (icon_big as usize, icon_small as usize);
    let mon = crate::host::primary_monitor_bounds();
    let sys_dpi = unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForSystem() }.max(96);
    state.dpi.store(sys_dpi, Ordering::Release);
    let sys_scale = sys_dpi as f32 / 96.0;
    let monitors = crate::host::MonitorBounds::all();
    let (style, x, y, w, h, maximize) =
        compute_initial_window_on(couch, settings.window, &monitors, mon, sys_scale);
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

    let started = Instant::now();
    let mut next_repaint: Option<Instant> = Some(Instant::now());
    let mut last_place_check = Instant::now();

    struct ActiveSession {
        launch_meta: Arc<
            Mutex<(
                String,
                u8,
                Vec<peerparty_protocol::session::PaneSlot>,
                bool,
                Instant,
            )>,
        >,
        lib_count: usize,
        overlay_scale: f32,
        done_rx: std::sync::mpsc::Receiver<(
            String,
            String,
            u8,
            SystemTime,
            Duration,
            Result<u32, String>,
            Option<crate::ui::SwitchGameRequest>,
        )>,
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
            && let Some((key, name, args, split_players)) =
                app_slot.as_mut().and_then(|a| a.take_inprocess_split())
        {
            mark_launch_start();
            let lib_count = app_slot.as_ref().map_or(0, |a| a.library_count());
            let overlay_scale = app_slot.as_ref().map_or(1.0, |a| a.overlay_scale());
            let target_bounds = target_monitor_from_args(&args);
            let launching_slots = crate::ui::shell_chrome::launching_slots_from_args(
                &args,
                usize::from(split_players),
            );
            let staggered =
                crate::ui::shell_chrome::launching_is_staggered(&args, usize::from(split_players));
            state.session_restored.clear();
            crate::launch::shell_note(&format!(
                "in-process split-screen start: t+0ms players={split_players} staggered={staggered}"
            ));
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
                morph_for_launch(
                    hwnd,
                    &state,
                    &ctx,
                    started,
                    &name,
                    split_players,
                    &launching_slots,
                    staggered,
                    lib_count,
                    overlay_scale,
                    target_bounds,
                );
            }
            crate::host::set_unified_shell_mode(true);
            crate::host::register_persistent_shell(hwnd as usize);
            let (tx, rx) = std::sync::mpsc::channel();
            let hwnd_raw = hwnd as usize;
            let launch_meta = Arc::new(Mutex::new((
                name.clone(),
                split_players,
                launching_slots,
                staggered,
                Instant::now(),
            )));
            let t_meta = launch_meta.clone();
            let t_name = name;
            match std::thread::Builder::new().name("peerparty-session".into()).spawn(move || {
                let mut cur_key = key;
                let mut cur_name = t_name;
                let mut cur_args = args;
                let mut cur_players = split_players;
                let mut cur_started_wall = SystemTime::now();
                let mut cur_started = Instant::now();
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
                            *t_meta.lock() = (req.name.clone(), req.split_players, next_slots, next_staggered, Instant::now());
                            cur_key = req.key;
                            cur_name = req.name;
                            cur_args = req.args;
                            cur_players = req.split_players;
                            cur_started_wall = SystemTime::now();
                            cur_started = Instant::now();
                            unsafe { PostMessageW(hwnd_raw as HWND, WM_APP_REPAINT, 0, 0) };
                            continue;
                        }
                        pending_non_split_switch = Some(req);
                    }
                    break;
                }
                let _ = tx.send((cur_key, cur_name, cur_players, cur_started_wall, cur_started.elapsed(), res, pending_non_split_switch));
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
            let in_session = state.mode() == ShellMode::Session;

            let finished = match sess.done_rx.try_recv() {
                Ok(v) => Some(Ok(v)),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(Err(())),
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
            };
            if let Some(outcome) = finished {
                let Some(sess) = active_session.take() else {
                    continue;
                };
                if let Some(j) = sess.join {
                    let _ = j.join();
                }
                crate::host::set_unified_shell_mode(false);
                crate::host::clear_persistent_shell();
                // Safety net: if the session thread panicked while still in MODE_SESSION,
                // reclaim launcher mode immediately (keeping geometry deferred until we
                // paint the first Library frame so there is zero black flash).
                if state.mode() == ShellMode::Session {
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
                    let g = sess.launch_meta.lock();
                    (g.0.clone(), g.1)
                };
                let (
                    key,
                    name,
                    split_players,
                    started_wall,
                    run_duration,
                    res,
                    pending_non_split_switch,
                ) = match outcome {
                    Ok(v) => v,
                    Err(()) => (
                        String::new(),
                        fallback_name,
                        fallback_players,
                        SystemTime::now(),
                        Duration::ZERO,
                        Err("session thread exited unexpectedly".into()),
                        None,
                    ),
                };
                let evicted = state.underlay_evicted.take();
                crate::launch::shell_note(&format!(
                    "in-process split-screen ended: result={res:?} evicted={evicted} switch={}",
                    pending_non_split_switch
                        .as_ref()
                        .map_or("none", |r| r.name.as_str())
                ));
                // Ensure the persistent `Gpu` is present (it was returned by `HostWindow::drop`;
                // only fall back to recreating it if the session thread panicked without returning it).
                {
                    let mut gg = state.gpu.lock();
                    if gg.is_none() {
                        *gg = Gpu::start(hwnd);
                    }
                    if let Some(g) = gg.as_ref() {
                        g.set_transparency(false);
                    }
                }
                if state.gpu.lock().is_none() {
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
                app.on_inprocess_split_ended(
                    &key,
                    &name,
                    split_players,
                    started_wall,
                    run_duration,
                    res,
                );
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
                        raw.viewports
                            .entry(egui::ViewportId::ROOT)
                            .or_default()
                            .native_pixels_per_point = Some(ppp);
                        app.set_window_chrome(!couch, unsafe { IsZoomed(hwnd) != 0 });
                        app.step_logic(&ctx);
                        let out = ctx.run_ui(raw, |ui| app.draw_frame(ui));
                        if let Some(g) = state.gpu.lock().as_ref() {
                            g.queue_underlay_delta(out.textures_delta);
                        } else {
                            let mut td = out.textures_delta;
                            td.clear();
                        }
                        if pass == 0 {
                            // Give background cover-art decoders up to ~45 ms to finish
                            // visible thumbnails before pass 1 settles Frame 0 layout.
                            while warm_start.elapsed() < Duration::from_millis(45) {
                                if !ctx.has_requested_repaint()
                                    && !state.repaint.swap(false, Ordering::AcqRel)
                                {
                                    break;
                                }
                                std::thread::sleep(Duration::from_millis(6));
                            }
                        }
                    }
                }

                // Helper to paint one Library frame and optionally wait for DXGI Present()
                // at the current client size.
                let mut paint_library =
                    |wait_timeout: Option<Duration>, maximized_override: Option<bool>| {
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
                        raw.viewports
                            .entry(egui::ViewportId::ROOT)
                            .or_default()
                            .native_pixels_per_point = Some(ppp);
                        app.set_window_chrome(
                            !couch,
                            maximized_override.unwrap_or_else(|| unsafe { IsZoomed(hwnd) != 0 }),
                        );
                        app.step_logic(&ctx);
                        let out = ctx.run_ui(raw, |ui| app.draw_frame(ui));
                        let shapes = ctx.tessellate(out.shapes, ppp);
                        let guard = state.gpu.lock();
                        if let Some(g) = guard.as_ref() {
                            let before = g.present_seq();
                            g.set_underlay(
                                Some(EguiLayer {
                                    shapes,
                                    pixels_per_point: ppp,
                                }),
                                out.textures_delta,
                            );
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
                    let glide_target = (*state.saved_screen_rect.lock())
                        .map(clamp_glide_target_to_surviving_monitor);
                    if let Some(dst) = glide_target {
                        // Paint warmed-up Library first while still borderless fullscreen so the
                        // glide starts on a live Library frame with zero black/stale flash.
                        paint_library(Some(Duration::from_millis(120)), Some(false));
                        let mut src: RECT = unsafe { std::mem::zeroed() };
                        if unsafe { GetWindowRect(hwnd, &mut src) } != 0
                            && (src.left != dst.left
                                || src.top != dst.top
                                || src.right != dst.right
                                || src.bottom != dst.bottom)
                        {
                            // Smooth 180 ms cubic ease-out glide from fullscreen down to the saved
                            // screen-space windowed rect while continuously rendering the live Library.
                            state.restoring_placement.store(true, Ordering::Release);
                            let glide_start = Instant::now();
                            let glide_dur = Duration::from_millis(180);
                            loop {
                                let t = (glide_start.elapsed().as_secs_f32()
                                    / glide_dur.as_secs_f32())
                                .clamp(0.0, 1.0);
                                let ease = 1.0 - (1.0 - t).powi(3);
                                let lerp_i = |a: i32, b: i32| {
                                    (a as f32 + (b - a) as f32 * ease).round() as i32
                                };
                                let x = lerp_i(src.left, dst.left);
                                let y = lerp_i(src.top, dst.top);
                                let w = (lerp_i(src.right, dst.right) - x).max(MIN_W);
                                let h = (lerp_i(src.bottom, dst.bottom) - y).max(MIN_H);
                                unsafe {
                                    SetWindowPos(
                                        hwnd,
                                        std::ptr::null_mut(),
                                        x,
                                        y,
                                        w,
                                        h,
                                        SWP_NOZORDER | SWP_NOACTIVATE,
                                    );
                                }
                                let mut m: MSG = unsafe { std::mem::zeroed() };
                                while unsafe {
                                    PeekMessageW(&mut m, std::ptr::null_mut(), 0, 0, PM_REMOVE)
                                } != 0
                                {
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

                state.session_restored.clear();
                app_slot = Some(app);
                state.resized.store(true, Ordering::Release);
                state.repaint.store(true, Ordering::Release);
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

            // If returning from a split->split game whose underlay textures were evicted,
            // recreate `ctx` before drawing the Launching `Session` tab for the next game.
            if state.underlay_evicted.take() {
                ctx = make_egui_context(hwnd);
            }
            let (cur_name, cur_players, cur_slots, cur_staggered) = {
                let g = sess.launch_meta.lock();
                (g.0.clone(), g.1, g.2.clone(), g.3)
            };

            // Still booting before `HostWindow::attach_persistent` morphs this window: render
            // the animated Launching `Session` tab at 60 FPS on our live `Gpu`.
            let (cw, ch) = client_size(hwnd);
            let ppp = launching_ppp(state.dpi.load(Ordering::Relaxed), sess.overlay_scale);
            state
                .launching_ppp_bits
                .store(ppp.to_bits(), Ordering::Release);
            let screen = vec2(cw as f32 / ppp, ch as f32 / ppp);
            let events: Vec<egui::Event> = state.events.lock().drain(..).collect();
            let mut raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, screen)),
                time: Some(started.elapsed().as_secs_f64()),
                focused: state.focused.load(Ordering::Acquire),
                events,
                ..Default::default()
            };
            raw.viewports
                .entry(egui::ViewportId::ROOT)
                .or_default()
                .native_pixels_per_point = Some(ppp);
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
            *state.drag_rect_px.lock() =
                if !couch && !state.fullscreen_morphed.load(Ordering::Acquire) && !popup_open {
                    drag_rect.map(|r| rect_to_px(r, ppp))
                } else {
                    None
                };
            *state.cursor.lock() = out.platform_output.cursor_icon;
            if cancel {
                crate::host::close_session();
            }
            if let Some(act) = chrome_act {
                match act {
                    crate::ui::shell_chrome::WindowChromeAction::Minimize => {
                        unsafe { ShowWindow(hwnd, SW_MINIMIZE) };
                    }
                    crate::ui::shell_chrome::WindowChromeAction::ToggleMaximize => {
                        unsafe {
                            ShowWindow(hwnd, if maximized { SW_RESTORE } else { SW_MAXIMIZE })
                        };
                    }
                    crate::ui::shell_chrome::WindowChromeAction::Close => {
                        state.close_requested.store(true, Ordering::Release);
                    }
                }
            }
            let shapes = ctx.tessellate(out.shapes, ppp);
            if let Some(g) = state.gpu.lock().as_ref() {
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
            let (cw, ch) = client_size(hwnd);
            let ppp = (state.dpi.load(Ordering::Relaxed).max(96) as f32) / 96.0;
            let screen = vec2(cw as f32 / ppp, ch as f32 / ppp);
            let events: Vec<egui::Event> = state.events.lock().drain(..).collect();
            let mut raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, screen)),
                time: Some(started.elapsed().as_secs_f64()),
                focused: state.focused.load(Ordering::Acquire),
                events,
                ..Default::default()
            };
            raw.viewports
                .entry(egui::ViewportId::ROOT)
                .or_default()
                .native_pixels_per_point = Some(ppp);

            app.set_window_chrome(!couch, unsafe { IsZoomed(hwnd) != 0 });
            app.prepare_raw_input(&ctx, &mut raw);
            app.step_logic(&ctx);
            let out = ctx.run_ui(raw, |ui| app.draw_frame(ui));
            let popup_open = egui::Popup::is_any_open(&ctx);
            *state.drag_rect_px.lock() = if !couch
                && !state.fullscreen_morphed.load(Ordering::Acquire)
                && !popup_open
                && !app.has_modal()
            {
                app.titlebar_drag_rect().map(|r| rect_to_px(r, ppp))
            } else {
                None
            };

            // Apply cursor, clipboard copy, open URL, and viewport commands.
            *state.cursor.lock() = out.platform_output.cursor_icon;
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
                            unsafe {
                                ShowWindow(hwnd, if *want { SW_MAXIMIZE } else { SW_RESTORE })
                            };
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
                if let Some(g) = state.gpu.lock().as_ref() {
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
            if let Some(g) = state.gpu.lock().as_ref() {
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
            if !couch && last_place_check.elapsed() >= Duration::from_secs(1) {
                last_place_check = Instant::now();
                app.save_window_place(window_place(hwnd));
            }
        } else {
            // Sleep cleanly with 0% CPU until the next Win32 message or egui repaint timer.
            let wait_ms = match next_repaint {
                Some(t) => t
                    .saturating_duration_since(Instant::now())
                    .as_millis()
                    .min(250) as u32,
                None => 250,
            };
            unsafe {
                MsgWaitForMultipleObjects(0, std::ptr::null(), 0, wait_ms.max(1), QS_ALLINPUT);
            }
        }
    }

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
    let _ = PointCheck(POINT { x: 0, y: 0 });
    Ok(())
}

/// Morphs the persistent launcher window to borderless fullscreen once at split-screen
/// launch start, pre-presenting the Launching `Session` tab on the same VSync boundary.
fn morph_for_launch(
    hwnd: HWND,
    state: &ShellState,
    ctx: &egui::Context,
    started: Instant,
    name: &str,
    split_players: u8,
    launching_slots: &[peerparty_protocol::session::PaneSlot],
    staggered: bool,
    lib_count: usize,
    overlay_scale: f32,
    target_bounds: crate::host::MonitorBounds,
) {
    let morph_start = Instant::now();
    save_window_placement_if_needed(hwnd, state);
    if unsafe { IsIconic(hwnd) } != 0 {
        unsafe { ShowWindow(hwnd, SW_RESTORE) };
    }
    let from_size = client_size(hwnd);
    let target_size = (target_bounds.width.max(1), target_bounds.height.max(1));
    let use_dcomp_pre_resize = state.gpu.lock().as_ref().is_some_and(Gpu::is_composition);
    // Freeze the last clean Library frame while preparing Launching meshes so
    // the render thread never races ahead to present a stale Library frame at
    // the expanded fullscreen size.
    if let Some(g) = state.gpu.lock().as_ref() {
        g.set_hold_frame(true);
    }
    struct ClearSizeOverride<'a>(&'a ShellState);
    impl Drop for ClearSizeOverride<'_> {
        fn drop(&mut self) {
            if let Some(g) = self.0.gpu.lock().as_ref() {
                g.clear_target_size_override();
                g.set_hold_frame(false);
            }
        }
    }
    let _clear_override = ClearSizeOverride(state);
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
        state
            .launching_ppp_bits
            .store(ppp.to_bits(), Ordering::Release);
        let screen = vec2(cw as f32 / ppp, ch as f32 / ppp);
        let mut raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, screen)),
            time: Some(started.elapsed().as_secs_f64()),
            focused: state.focused.load(Ordering::Acquire),
            ..Default::default()
        };
        raw.viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(ppp);
        let out = ctx.run_ui(raw, |ui| {
            let _ = crate::ui::shell_chrome::draw_launching_shell(
                ui,
                screen,
                name,
                usize::from(split_players),
                launching_slots,
                staggered,
                lib_count,
                false,
                false,
            );
        });
        let shapes = ctx.tessellate(out.shapes, ppp);
        Some((
            EguiLayer {
                shapes,
                pixels_per_point: ppp,
            },
            out.textures_delta,
        ))
    };
    let present_launching = |frame: Option<(EguiLayer, egui::TexturesDelta)>,
                             size: (u32, u32),
                             dcomp_override: bool| {
        let Some((layer, mut delta)) = frame else {
            return;
        };
        let guard = state.gpu.lock();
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
    let pre_size = if use_dcomp_pre_resize {
        target_size
    } else {
        client_size(hwnd)
    };
    if let Some((_, mut warm_delta)) = build_launching(pre_size) {
        if let Some(g) = state.gpu.lock().as_ref() {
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
    *state.drag_rect_px.lock() = None;
    unsafe {
        let was_visible = IsWindowVisible(hwnd) != 0;
        let is_fg = was_visible && GetForegroundWindow() == hwnd;
        let style = if was_visible {
            COMPOSITOR_STYLE
        } else {
            COMPOSITOR_STYLE & !WS_VISIBLE
        };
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

struct PointCheck(#[allow(dead_code)] POINT);
