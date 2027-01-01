//! In-process split-screen session lifecycle for the unified Win32 + D3D11 shell.
//!
//! Handles starting the background session thread, early fullscreen morphing, drawing the
//! animated Launching `Session` tab before compositor handoff, and restoring the Library
//! window (with offscreen texture warmup and cubic ease-out geometry glide) on exit.

use super::*;

type LaunchMeta = (
    String,
    u8,
    Vec<peerparty_protocol::session::PaneSlot>,
    bool,
    Instant,
);

pub(super) type SessionOutcome = (
    String,
    String,
    u8,
    SystemTime,
    Duration,
    Result<u32, peerparty_shell_ui::desktop::InProcessSplitError>,
    Option<crate::ui::SwitchGameRequest>,
    Option<Box<DesktopState>>,
);

pub(super) struct SessionEnv<'a> {
    pub(super) hwnd: HWND,
    pub(super) state: &'a Arc<ShellState>,
    pub(super) started: Instant,
    pub(super) couch: bool,
}

pub(super) struct ActiveSession {
    pub(super) launch_meta: Arc<Mutex<LaunchMeta>>,
    cached_meta: Option<(
        Instant,
        String,
        u8,
        Vec<peerparty_protocol::session::PaneSlot>,
        bool,
    )>,
    pub(super) lib_badge: Option<String>,
    pub(super) overlay_scale: f32,
    pub(super) done_rx: std::sync::mpsc::Receiver<SessionOutcome>,
    pub(super) join: Option<std::thread::JoinHandle<()>>,
    pub(super) close_forwarded: bool,
}

struct LaunchMorphInfo<'a> {
    name: &'a str,
    split_players: u8,
    launching_slots: &'a [peerparty_protocol::session::PaneSlot],
    staggered: bool,
    lib_badge: Option<&'a str>,
    overlay_scale: f32,
    target_bounds: peerparty_host::MonitorBounds,
}

pub(super) fn ease_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

pub(super) fn lerp_glide_rect(src: RECT, dst: RECT, ease: f32) -> (i32, i32, i32, i32) {
    let lerp_i = |a: i32, b: i32| (a as f32 + (b - a) as f32 * ease).round() as i32;
    let x = lerp_i(src.left, dst.left);
    let y = lerp_i(src.top, dst.top);
    let w = (lerp_i(src.right, dst.right) - x).max(MIN_W);
    let h = (lerp_i(src.bottom, dst.bottom) - y).max(MIN_H);
    (x, y, w, h)
}

pub(super) fn poll_session_done(sess: &ActiveSession) -> Option<Result<SessionOutcome, ()>> {
    match sess.done_rx.try_recv() {
        Ok(v) => Some(Ok(v)),
        Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(Err(())),
        Err(std::sync::mpsc::TryRecvError::Empty) => None,
    }
}

/// Starts a split-screen session on a dedicated thread so this single persistent window
/// stays visible, renders the Launching `Session` tab, and morphs in-place into the live
/// GPU compositor with zero vanish or D3D11 teardown.
pub(super) fn start_inprocess_session(
    env: &SessionEnv<'_>,
    ctx: &egui::Context,
    shell: &mut IdleShellUi,
    launch: (String, String, Vec<String>, u8),
) -> Option<ActiveSession> {
    let (key, name, args, split_players) = launch;
    mark_launch_start();
    let lib_count = shell.desktop().library_count();
    let lib_badge = (lib_count > 0).then(|| lib_count.to_string());
    let overlay_scale = shell.desktop().overlay_scale();
    let target_bounds = target_monitor_from_args(&args);
    let launching_slots =
        crate::ui::shell_chrome::launching_slots_from_args(&args, usize::from(split_players));
    let staggered =
        crate::ui::shell_chrome::launching_is_staggered(&args, usize::from(split_players));
    env.state.session_restored.clear();
    crate::launch::shell_note(&format!(
        "in-process split-screen start: t+0ms players={split_players} staggered={staggered}"
    ));
    ctx.forget_all_images();
    let handed_app = shell.take_desktop().map(|mut desktop| {
        if !env.couch {
            desktop.save_window_place(window_place(env.hwnd));
        }
        desktop.clear_cached_textures();
        desktop
    });
    // Morph to borderless fullscreen *once* immediately on launch start so the window
    // never jumps or flickers when `morph_to_session` attaches.
    if !env.couch && !env.state.lifecycle.snapshot().is_fullscreen_morphed() {
        let info = LaunchMorphInfo {
            name: &name,
            split_players,
            launching_slots: &launching_slots,
            staggered,
            lib_badge: lib_badge.as_deref(),
            overlay_scale,
            target_bounds,
        };
        morph_for_launch(env, ctx, &info);
    }
    peerparty_host::set_unified_shell_mode(true);
    peerparty_host::register_persistent_shell(env.hwnd as usize);
    let (tx, rx) = std::sync::mpsc::channel();
    let launch_meta = Arc::new(Mutex::new((
        name.clone(),
        split_players,
        launching_slots,
        staggered,
        Instant::now(),
    )));
    let handed_app = Arc::new(Mutex::new(handed_app));
    match spawn_session_thread(
        env.hwnd as usize,
        Arc::clone(env.state),
        launch_meta.clone(),
        tx,
        Arc::clone(&handed_app),
        (key, name, args, split_players),
    ) {
        Ok(handle) => Some(ActiveSession {
            launch_meta,
            cached_meta: None,
            lib_badge,
            overlay_scale,
            done_rx: rx,
            join: Some(handle),
            close_forwarded: false,
        }),
        Err(e) => {
            rollback_failed_session_start(env, ctx, shell, handed_app.lock().take(), e);
            None
        }
    }
}

fn spawn_session_thread(
    hwnd_raw: usize,
    state: Arc<ShellState>,
    t_meta: Arc<Mutex<LaunchMeta>>,
    tx: std::sync::mpsc::Sender<SessionOutcome>,
    handed_app: Arc<Mutex<Option<Box<DesktopState>>>>,
    initial: (String, String, Vec<String>, u8),
) -> std::io::Result<std::thread::JoinHandle<()>> {
    let (mut cur_key, mut cur_name, mut cur_args, mut cur_players) = initial;
    std::thread::Builder::new()
        .name("peerparty-session".into())
        .spawn(move || {
            struct WakeShellOnDrop(usize);
            impl Drop for WakeShellOnDrop {
                fn drop(&mut self) {
                    // SAFETY: `PostMessageW` is thread-safe; wakes the shell loop on exit or panic.
                    unsafe { PostMessageW(self.0 as HWND, WM_APP_REPAINT, 0, 0) };
                }
            }
            let _wake_on_drop = WakeShellOnDrop(hwnd_raw);
            let handoff = peerparty_host::SessionHandoff::enter(handed_app.lock().take());
            let mut cur_started_wall = SystemTime::now();
            let mut cur_started = Instant::now();
            let mut res;
            let mut pending_non_split_switch = None;
            loop {
                res = crate::cli::run_launch_in_process(&cur_args)
                    .map_err(|e| peerparty_shell_ui::desktop::InProcessSplitError::Launch(e.to_string()));
                if let Some(req) = handoff.take_pending_switch() {
                    if state.close_requested.load(Ordering::Acquire) {
                        break;
                    }
                    if req.split_players >= 2 {
                        crate::launch::shell_note(&format!(
                            "in-process split->split switch: launching {} ({}P) directly in the same window",
                            req.name, req.split_players
                        ));
                        let next_slots = crate::ui::shell_chrome::launching_slots_from_args(
                            &req.args,
                            usize::from(req.split_players),
                        );
                        let next_staggered = crate::ui::shell_chrome::launching_is_staggered(
                            &req.args,
                            usize::from(req.split_players),
                        );
                        *t_meta.lock() = (
                            req.name.clone(),
                            req.split_players,
                            next_slots,
                            next_staggered,
                            Instant::now(),
                        );
                        cur_key = req.key;
                        cur_name = req.name;
                        cur_args = req.args;
                        cur_players = req.split_players;
                        cur_started_wall = SystemTime::now();
                        cur_started = Instant::now();
                        peerparty_rt::shell_state::reset_close_asked();
                        // SAFETY: `PostMessageW` is thread-safe; wakes the shell loop for repaint.
                        unsafe { PostMessageW(hwnd_raw as HWND, WM_APP_REPAINT, 0, 0) };
                        continue;
                    }
                    pending_non_split_switch = Some(req);
                }
                break;
            }
            let returned_app = handoff.into_desktop();
            let _ = tx.send((
                cur_key,
                cur_name,
                cur_players,
                cur_started_wall,
                cur_started.elapsed(),
                res,
                pending_non_split_switch,
                returned_app,
            ));
        })
}

fn rollback_failed_session_start(
    env: &SessionEnv<'_>,
    ctx: &egui::Context,
    shell: &mut IdleShellUi,
    returned_app: Option<Box<DesktopState>>,
    err: std::io::Error,
) {
    peerparty_host::set_unified_shell_mode(false);
    peerparty_host::clear_persistent_shell();
    env.state.launching_ppp_bits.store(0, Ordering::Release);
    if !env.couch && env.state.lifecycle.snapshot().is_fullscreen_morphed() {
        set_dwm_transitions_disabled(env.hwnd, true);
        // SAFETY: Called on `env.hwnd`'s owning thread with a valid `ShellState`.
        unsafe { finish_window_restore(env.hwnd, env.state) };
        dwm_flush();
        set_dwm_transitions_disabled(env.hwnd, false);
    }
    let mut desktop = returned_app.unwrap_or_else(|| {
        let mut fresh = Box::new(DesktopState::new(
            ctx.clone(),
            Settings::load(),
            crate::ui::backend(),
        ));
        fresh.enable_inprocess_split();
        fresh
    });
    desktop.detach_embedded();
    desktop.say_public(format!("Failed to start session thread: {err}"), false);
    shell.put_desktop(desktop);
}

/// Reclaims launcher ownership when a split-screen session thread exits.
/// Returns `true` if the outer shell event loop should break and exit.
pub(super) fn finish_inprocess_session(
    env: &SessionEnv<'_>,
    ctx: &mut egui::Context,
    shell: &mut IdleShellUi,
    sess: ActiveSession,
    outcome: Result<SessionOutcome, ()>,
) -> bool {
    if let Some(j) = sess.join {
        let _ = j.join();
    }
    peerparty_host::set_unified_shell_mode(false);
    peerparty_host::clear_persistent_shell();
    // Safety net: if the session thread panicked while still in MODE_SESSION,
    // reclaim launcher mode immediately (keeping geometry deferred until we
    // paint the first Library frame so there is zero black flash).
    if env.state.mode() == ShellMode::Session {
        // SAFETY: Called on `env.hwnd`'s owning thread with valid `env.state`.
        unsafe { restore_to_shell(env.hwnd, env.state, false, true, None) };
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
        returned_app,
    ) = match outcome {
        Ok(v) => v,
        Err(()) => (
            String::new(),
            fallback_name,
            fallback_players,
            SystemTime::now(),
            Duration::ZERO,
            Err(peerparty_shell_ui::desktop::InProcessSplitError::ThreadExitedUnexpectedly),
            None,
            None,
        ),
    };
    let mut desktop = returned_app.unwrap_or_else(|| {
        let mut fresh = Box::new(DesktopState::new(
            ctx.clone(),
            Settings::load(),
            crate::ui::backend(),
        ));
        fresh.enable_inprocess_split();
        fresh
    });
    desktop.detach_embedded();
    if env.state.close_requested.load(Ordering::Acquire) {
        shell.put_desktop(desktop);
        return true;
    }
    let evicted = env.state.underlay_evicted.take();
    crate::launch::shell_note(&format!(
        "in-process split-screen ended: result={res:?} evicted={evicted} switch={}",
        pending_non_split_switch
            .as_ref()
            .map_or("none", |r| r.name.as_str())
    ));
    // Ensure the persistent `Gpu` is present (it was returned by `HostWindow::drop`;
    // only fall back to recreating it if the session thread panicked without returning it).
    let has_gpu = {
        let mut gg = env.state.gpu.lock();
        if gg.is_none() {
            *gg = Gpu::start(env.hwnd);
        }
        if let Some(g) = gg.as_ref() {
            g.set_transparency(false);
            true
        } else {
            false
        }
    };
    if !has_gpu {
        crate::launch::shell_note("error: Gpu::start failed after session exit");
        shell.put_desktop(desktop);
        return true;
    }
    let dpi_now = win_dwm::window_dpi(env.hwnd);
    env.state.dpi.store(dpi_now, Ordering::Release);
    env.state.launching_ppp_bits.store(0, Ordering::Release);
    if evicted {
        // Underlay texture cache was evicted during gameplay: start a clean
        // `egui::Context` so the font atlas and covers upload cleanly to the
        // reused `Gpu` with zero partial-patch misses.
        *ctx = make_egui_context(env.hwnd);
    }
    desktop.reset_gpu_context(ctx.clone());
    desktop.on_inprocess_split_ended(&key, &name, split_players, started_wall, run_duration, res);
    if let Some(req) = pending_non_split_switch {
        desktop.queue_inprocess_switch(req);
    }
    shell.put_desktop(desktop);

    // SAFETY: `IsIconic` only queries window state for `env.hwnd`.
    if evicted && unsafe { IsIconic(env.hwnd) } == 0 {
        warmup_library_underlay(env, ctx, shell);
    }

    if restore_window_after_session(env, ctx, shell) {
        return true;
    }

    env.state.session_restored.clear();
    env.state.resized.store(true, Ordering::Release);
    env.state.repaint.store(true, Ordering::Release);
    false
}

fn prepare_library_frame(
    env: &SessionEnv<'_>,
    shell: &mut IdleShellUi,
    maximized_override: Option<bool>,
) -> ((u32, u32), f32, egui::RawInput) {
    let (cw, ch) = client_size(env.hwnd);
    let dpi_cur = win_dwm::window_dpi(env.hwnd);
    env.state.dpi.store(dpi_cur, Ordering::Release);
    let ppp = dpi_cur as f32 / 96.0;
    let screen = vec2(cw as f32 / ppp, ch as f32 / ppp);
    let mut raw = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, screen)),
        time: Some(env.started.elapsed().as_secs_f64()),
        focused: env.state.focused.load(Ordering::Acquire),
        ..Default::default()
    };
    raw.viewports
        .entry(egui::ViewportId::ROOT)
        .or_default()
        .native_pixels_per_point = Some(ppp);
    shell.desktop_mut().set_window_chrome(
        !env.couch,
        // SAFETY: `IsZoomed` only queries window state for `env.hwnd`.
        maximized_override.unwrap_or_else(|| unsafe { IsZoomed(env.hwnd) != 0 }),
    );
    ((cw, ch), ppp, raw)
}

/// Queues `TexturesDelta` directly into `Gpu` in pass order during offscreen warm-up so
/// font-atlas and decoded cover textures are never lost if the window minimizes or closes
/// before the first `set_underlay`.
fn warmup_library_underlay(env: &SessionEnv<'_>, ctx: &egui::Context, shell: &mut IdleShellUi) {
    let warm_start = Instant::now();
    for pass in 0..2 {
        let (_size, _ppp, raw) = prepare_library_frame(env, shell, None);
        shell.step_logic(ctx);
        let out = ctx.run_ui(raw, |ui| shell.draw_frame(ui));
        if let Some(g) = env.state.gpu.lock().as_ref() {
            g.queue_underlay_delta(out.textures_delta);
        } else {
            let mut td = out.textures_delta;
            td.clear();
        }
        if pass == 0 {
            // Give background cover-art decoders up to ~45 ms to finish visible
            // thumbnails before pass 1 settles Frame 0 layout; exit immediately
            // if no repaint is pending or once a background decode signals `repaint`.
            if !env.state.repaint.swap(false, Ordering::AcqRel) && ctx.has_requested_repaint() {
                let deadline = warm_start + Duration::from_millis(45);
                while let Some(rem) = deadline.checked_duration_since(Instant::now()) {
                    if env.state.repaint.swap(false, Ordering::AcqRel) || rem.is_zero() {
                        break;
                    }
                    std::thread::sleep(rem.min(Duration::from_millis(6)));
                }
            }
        }
    }
}

/// Paints one Library frame and optionally waits for DXGI `Present()` at the current client size.
fn paint_library_frame(
    env: &SessionEnv<'_>,
    ctx: &egui::Context,
    shell: &mut IdleShellUi,
    wait_timeout: Option<Duration>,
    maximized_override: Option<bool>,
) {
    // SAFETY: `IsIconic` only queries window state for `env.hwnd`.
    if unsafe { IsIconic(env.hwnd) } != 0 {
        return;
    }
    let ((cw, ch), ppp, raw) = prepare_library_frame(env, shell, maximized_override);
    shell.step_logic(ctx);
    let out = ctx.run_ui(raw, |ui| shell.draw_frame(ui));
    let shapes = ctx.tessellate(out.shapes, ppp);
    let guard = env.state.gpu.lock();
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
            g.wait_for_present_size(env.hwnd, before, (cw, ch), timeout);
        }
    } else {
        let mut td = out.textures_delta;
        td.clear();
    }
}

/// Restores desktop window chrome and placement (if morphed and not couch) without black
/// flashes or DWM bounce animations. Returns `true` if close was requested during glide.
fn restore_window_after_session(
    env: &SessionEnv<'_>,
    ctx: &egui::Context,
    shell: &mut IdleShellUi,
) -> bool {
    if !env.couch && env.state.lifecycle.snapshot().is_fullscreen_morphed() {
        let glide_target =
            (*env.state.saved_screen_rect.lock()).map(clamp_glide_target_to_surviving_monitor);
        if let Some(dst) = glide_target {
            // Paint warmed-up Library first while still borderless fullscreen so the
            // glide starts on a live Library frame with zero black/stale flash.
            paint_library_frame(
                env,
                ctx,
                shell,
                Some(Duration::from_millis(120)),
                Some(false),
            );
            // SAFETY: `RECT` is a plain-old-data Win32 struct safe to zero-initialize.
            let mut src: RECT = unsafe { std::mem::zeroed() };
            // SAFETY: `src` is valid for writes by `GetWindowRect`.
            if unsafe { GetWindowRect(env.hwnd, &mut src) } != 0
                && (src.left != dst.left
                    || src.top != dst.top
                    || src.right != dst.right
                    || src.bottom != dst.bottom)
            {
                // Smooth 180 ms cubic ease-out glide from fullscreen down to the saved
                // screen-space windowed rect while continuously rendering the live Library.
                env.state.lifecycle.set_restoring_placement(true);
                let glide_start = Instant::now();
                let glide_dur = Duration::from_millis(180);
                loop {
                    let t = (glide_start.elapsed().as_secs_f32() / glide_dur.as_secs_f32())
                        .clamp(0.0, 1.0);
                    let (x, y, w, h) = lerp_glide_rect(src, dst, ease_out_cubic(t));
                    // SAFETY: Repositions valid `env.hwnd` on its owning thread.
                    unsafe {
                        SetWindowPos(
                            env.hwnd,
                            std::ptr::null_mut(),
                            x,
                            y,
                            w,
                            h,
                            SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                    }
                    pump_win32_messages(env.state);
                    if env.state.close_requested.load(Ordering::Acquire) {
                        break;
                    }
                    paint_library_frame(
                        env,
                        ctx,
                        shell,
                        Some(Duration::from_millis(20)),
                        Some(false),
                    );
                    if t >= 1.0 {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(4));
                }
                env.state.lifecycle.set_restoring_placement(false);
            }
            if env.state.close_requested.load(Ordering::Acquire) {
                return true;
            }
            set_dwm_transitions_disabled(env.hwnd, true);
            // SAFETY: Called on `env.hwnd`'s owning thread with valid `env.state`.
            unsafe { finish_window_restore(env.hwnd, env.state) };
            paint_library_frame(env, ctx, shell, Some(Duration::from_millis(120)), None);
            dwm_flush();
            set_dwm_transitions_disabled(env.hwnd, false);
        } else {
            // Restoring to maximized: paint warmed-up Library at fullscreen first with
            // the maximized chrome glyph so DWM holds a live Library frame during the
            // style/size swap, then restore atomically with DWM transitions disabled.
            paint_library_frame(
                env,
                ctx,
                shell,
                Some(Duration::from_millis(120)),
                Some(true),
            );
            set_dwm_transitions_disabled(env.hwnd, true);
            // SAFETY: Called on `env.hwnd`'s owning thread with valid `env.state`.
            unsafe { finish_window_restore(env.hwnd, env.state) };
            paint_library_frame(
                env,
                ctx,
                shell,
                Some(Duration::from_millis(120)),
                Some(true),
            );
            dwm_flush();
            set_dwm_transitions_disabled(env.hwnd, false);
        }
    } else {
        paint_library_frame(env, ctx, shell, Some(Duration::from_millis(120)), None);
    }
    false
}

/// Renders one frame of the animated Launching `Session` tab at 60 FPS on the live `Gpu`
/// while booting before `HostWindow::attach_persistent` morphs this window.
pub(super) fn draw_launching_frame(
    env: &SessionEnv<'_>,
    ctx: &mut egui::Context,
    sess: &mut ActiveSession,
) {
    // If returning from a split->split game whose underlay textures were evicted,
    // recreate `ctx` before drawing the Launching `Session` tab for the next game.
    if env.state.underlay_evicted.take() {
        *ctx = make_egui_context(env.hwnd);
    }
    {
        let g = sess.launch_meta.lock();
        if sess.cached_meta.as_ref().is_none_or(|c| c.0 != g.4) {
            sess.cached_meta = Some((g.4, g.0.clone(), g.1, g.2.clone(), g.3));
        }
    }
    let Some((_, cur_name, cur_players, cur_slots, cur_staggered)) = sess.cached_meta.as_ref()
    else {
        return;
    };

    let (cw, ch) = client_size(env.hwnd);
    let ppp = launching_ppp(env.state.dpi.load(Ordering::Relaxed), sess.overlay_scale);
    env.state
        .launching_ppp_bits
        .store(ppp.to_bits(), Ordering::Release);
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
    // SAFETY: `IsZoomed` only queries window state for `env.hwnd`.
    let maximized = unsafe { IsZoomed(env.hwnd) != 0 };
    let show_controls = env.state.lifecycle.snapshot().custom_chrome_active();
    let mut cancel = false;
    let mut chrome_act = None;
    let mut drag_rect = None;
    let out = ctx.run_ui(raw, |ui| {
        (cancel, chrome_act, drag_rect) = crate::ui::shell_chrome::draw_launching_shell(
            ui,
            crate::ui::shell_chrome::LaunchingShellArgs {
                screen,
                game_name: cur_name,
                player_count: usize::from(*cur_players),
                slots: cur_slots,
                staggered: *cur_staggered,
                lib_badge: sess.lib_badge.as_deref(),
                maximized,
                show_window_controls: show_controls,
            },
        );
    });
    let popup_open = egui::Popup::is_any_open(ctx);
    *env.state.drag_rect_px.lock() = if show_controls && !popup_open {
        drag_rect.map(|r| rect_to_px(r, ppp))
    } else {
        None
    };
    *env.state.cursor.lock() = out.platform_output.cursor_icon;
    if cancel {
        peerparty_host::close_session();
    }
    if let Some(act) = chrome_act {
        match act {
            crate::ui::shell_chrome::WindowChromeAction::Minimize => {
                // SAFETY: Minimizes valid `env.hwnd` on its owning thread.
                unsafe { ShowWindow(env.hwnd, SW_MINIMIZE) };
            }
            crate::ui::shell_chrome::WindowChromeAction::ToggleMaximize => {
                // SAFETY: Toggles maximize state of valid `env.hwnd` on its owning thread.
                unsafe { ShowWindow(env.hwnd, if maximized { SW_RESTORE } else { SW_MAXIMIZE }) };
            }
            crate::ui::shell_chrome::WindowChromeAction::Close => {
                env.state.close_requested.store(true, Ordering::Release);
            }
        }
    }
    let shapes = ctx.tessellate(out.shapes, ppp);
    super::set_underlay_or_clear(&env.state.gpu, shapes, ppp, out.textures_delta);
}

/// Morphs the persistent launcher window to borderless fullscreen once at split-screen
/// launch start, pre-presenting the Launching `Session` tab on the same VSync boundary.
fn morph_for_launch(env: &SessionEnv<'_>, ctx: &egui::Context, info: &LaunchMorphInfo<'_>) {
    let morph_start = Instant::now();
    save_window_placement_if_needed(env.hwnd, env.state);
    // SAFETY: `IsIconic` only queries window state for `env.hwnd`.
    if unsafe { IsIconic(env.hwnd) } != 0 {
        // SAFETY: Restores valid `env.hwnd` on its owning thread.
        unsafe { ShowWindow(env.hwnd, SW_RESTORE) };
    }
    let from_size = client_size(env.hwnd);
    let target_size = (
        info.target_bounds.width.max(1),
        info.target_bounds.height.max(1),
    );
    // Freeze the last clean Library frame while preparing Launching meshes so
    // the render thread never races ahead to present a stale Library frame at
    // the expanded fullscreen size.
    let use_dcomp_pre_resize = if let Some(g) = env.state.gpu.lock().as_ref() {
        g.set_hold_frame(true);
        g.is_composition()
    } else {
        false
    };
    struct ClearSizeOverride<'a>(&'a ShellState);
    impl Drop for ClearSizeOverride<'_> {
        fn drop(&mut self) {
            if let Some(g) = self.0.gpu.lock().as_ref() {
                g.clear_target_size_override();
                g.set_hold_frame(false);
            }
        }
    }
    let _clear_override = ClearSizeOverride(env.state);
    let build_launching = |size: (u32, u32)| -> Option<(EguiLayer, egui::TexturesDelta)> {
        // SAFETY: `IsIconic` only queries window state for `env.hwnd`.
        if unsafe { IsIconic(env.hwnd) } != 0 {
            return None;
        }
        let dpi_now = if use_dcomp_pre_resize && info.target_bounds.dpi >= 96 {
            info.target_bounds.dpi
        } else {
            win_dwm::window_dpi(env.hwnd)
        };
        env.state.dpi.store(dpi_now, Ordering::Release);
        let (cw, ch) = size;
        let ppp = launching_ppp(dpi_now, info.overlay_scale);
        env.state
            .launching_ppp_bits
            .store(ppp.to_bits(), Ordering::Release);
        let screen = vec2(cw as f32 / ppp, ch as f32 / ppp);
        let mut raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, screen)),
            time: Some(env.started.elapsed().as_secs_f64()),
            focused: env.state.focused.load(Ordering::Acquire),
            ..Default::default()
        };
        raw.viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(ppp);
        let out = ctx.run_ui(raw, |ui| {
            let _ = crate::ui::shell_chrome::draw_launching_shell(
                ui,
                crate::ui::shell_chrome::LaunchingShellArgs {
                    screen,
                    game_name: info.name,
                    player_count: usize::from(info.split_players),
                    slots: info.launching_slots,
                    staggered: info.staggered,
                    lib_badge: info.lib_badge,
                    maximized: false,
                    show_window_controls: false,
                },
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
        let guard = env.state.gpu.lock();
        if let Some(g) = guard.as_ref() {
            let before = g.present_seq();
            if dcomp_override {
                g.set_underlay_with_size_override(Some(layer), delta, Some(size));
            } else {
                g.set_underlay(Some(layer), delta);
            }
            g.wait_for_present_size(env.hwnd, before, size, Duration::from_millis(120));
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
        client_size(env.hwnd)
    };
    if let Some((_, mut warm_delta)) = build_launching(pre_size) {
        if let Some(g) = env.state.gpu.lock().as_ref() {
            g.queue_underlay_delta(warm_delta);
        } else {
            warm_delta.clear();
        }
    }
    let ready_frame = build_launching(pre_size);
    set_dwm_transitions_disabled(env.hwnd, true);
    set_window_corner_preference(env.hwnd, 1); // DWMWCP_DONOTROUND
    // SAFETY: `IsZoomed` only queries window state for `env.hwnd`.
    let was_zoomed = unsafe { IsZoomed(env.hwnd) != 0 };
    let need_vsync_align = use_dcomp_pre_resize && (from_size != target_size || was_zoomed);
    if need_vsync_align {
        dwm_flush();
    }
    let commit_start = Instant::now();
    present_launching(ready_frame, pre_size, use_dcomp_pre_resize);
    let pre_done = Instant::now();
    let (bw, bh) = (
        i32::try_from(info.target_bounds.width).unwrap_or(i32::MAX),
        i32::try_from(info.target_bounds.height).unwrap_or(i32::MAX),
    );
    env.state
        .lifecycle
        .transition(LifecycleEvent::BeginLaunchMorph);
    *env.state.drag_rect_px.lock() = None;
    // SAFETY: Queries visibility/foreground state and updates style/bounds of valid `env.hwnd`.
    unsafe {
        let was_visible = IsWindowVisible(env.hwnd) != 0;
        let is_fg = was_visible && GetForegroundWindow() == env.hwnd;
        let style = if was_visible {
            COMPOSITOR_STYLE
        } else {
            COMPOSITOR_STYLE & !WS_VISIBLE
        };
        SetWindowLongPtrW(env.hwnd, GWL_STYLE, style as isize);
        let (insert_after, flags) = early_morph_swp_target(was_visible, is_fg);
        SetWindowPos(
            env.hwnd,
            insert_after,
            info.target_bounds.x,
            info.target_bounds.y,
            bw,
            bh,
            flags,
        );
    }
    // Strip the extended DWM frame margin AFTER WS_CAPTION is removed so DWM
    // never sees an overlapped window with zero margins mid-morph.
    extend_frame_for_shadow(env.hwnd, 0);
    let swp_done = Instant::now();
    if !use_dcomp_pre_resize {
        let post_size = client_size(env.hwnd);
        let post_frame = build_launching(post_size);
        present_launching(post_frame, post_size, false);
    }
    dwm_flush();
    set_dwm_transitions_disabled(env.hwnd, false);
    let (after_w, after_h) = client_size(env.hwnd);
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
