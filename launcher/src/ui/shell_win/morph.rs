//! Initial window placement, session morph/restore transitions, and monitor clamping.

use super::*;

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

/// Computes initial physical window `(style, x, y, w, h, maximize)` from saved logical
/// `WindowPlace` across all connected monitors (matching each monitor's own DPI so mixed-DPI
/// multi-monitor positions restore without shifting or snapping back to Monitor 0).
pub(super) fn compute_initial_window_on(
    couch: bool,
    saved: Option<WindowPlace>,
    monitors: &[crate::host::MonitorBounds],
    mon: crate::host::MonitorBounds,
    sys_scale: f32,
) -> (u32, i32, i32, i32, i32, bool) {
    let mon_scale = (mon.dpi.max(96) as f32) / 96.0;
    let fallback_scale = sys_scale.max(mon_scale).max(1.0);
    if couch {
        return (
            WS_POPUP | WS_CLIPCHILDREN,
            mon.x,
            mon.y,
            mon.width as i32,
            mon.height as i32,
            false,
        );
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
                return (
                    WS_OVERLAPPEDWINDOW,
                    phys_x,
                    phys_y,
                    phys_w,
                    phys_h,
                    wp.maximized,
                );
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
                return (
                    WS_OVERLAPPEDWINDOW,
                    phys_x,
                    phys_y,
                    phys_w,
                    phys_h,
                    wp.maximized,
                );
            }
        }
        let phys_w = (logical_w * fallback_scale)
            .round()
            .max(MIN_W as f32 * fallback_scale) as i32;
        let phys_h = (logical_h * fallback_scale)
            .round()
            .max(MIN_H as f32 * fallback_scale) as i32;
        let phys_x = (wp.x * fallback_scale).round() as i32;
        let phys_y = (wp.y * fallback_scale).round() as i32;
        let on = platform::physical_on_screen(
            phys_x + phys_w / 2,
            phys_y + (12.0 * fallback_scale).round() as i32,
        );
        let (x, y) = if on {
            (phys_x, phys_y)
        } else {
            (
                mon.x + (mon.width as i32 - phys_w) / 2,
                mon.y + (mon.height as i32 - phys_h) / 2,
            )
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
pub(super) fn compute_initial_window(
    couch: bool,
    saved: Option<WindowPlace>,
    mon: crate::host::MonitorBounds,
    sys_scale: f32,
) -> (u32, i32, i32, i32, i32, bool) {
    compute_initial_window_on(couch, saved, &[mon], mon, sys_scale)
}

pub(super) static LAUNCH_T0: Mutex<Option<Instant>> = Mutex::new(None);

/// Marks `t+0ms` for split-screen launch transition diagnostics in `peerparty-shell-*.log`.
pub(super) fn mark_launch_start() {
    *LAUNCH_T0.lock() = Some(Instant::now());
}

/// Milliseconds elapsed since the active split-screen launch started (0 if none).
pub(crate) fn launch_elapsed_ms() -> u128 {
    LAUNCH_T0.lock().map_or(0, |t| t.elapsed().as_millis())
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

pub(super) fn launching_ppp(dpi: u32, overlay_scale: f32) -> f32 {
    ((dpi.max(96) as f32 / 96.0).clamp(0.75, 3.0) * overlay_scale.clamp(0.75, 1.5)).clamp(0.75, 3.0)
}

pub(super) fn target_monitor_from_args(args: &[String]) -> crate::host::MonitorBounds {
    let mon_num = args
        .windows(2)
        .find(|w| w[0] == "--monitor")
        .and_then(|w| w[1].parse::<u32>().ok())
        .or_else(|| {
            args.iter().find_map(|a| {
                a.strip_prefix("--monitor=")
                    .and_then(|v| v.parse::<u32>().ok())
            })
        });
    crate::host::initial_session_bounds(mon_num)
}

/// Saves the windowed/maximized placement only on the first morph so split->split
/// switches or early launch morphs never overwrite the user's normal desktop position.
pub(super) fn save_window_placement_if_needed(hwnd: HWND, st: &ShellState) {
    if st.couch.load(Ordering::Relaxed) {
        return;
    }
    let mut wp_guard = st.saved_wp.lock();
    if wp_guard.is_none() {
        let mut wp: WINDOWPLACEMENT = unsafe { std::mem::zeroed() };
        wp.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
        if unsafe { GetWindowPlacement(hwnd, &mut wp) } != 0 {
            *wp_guard = Some(wp);
        }
        if unsafe { IsZoomed(hwnd) == 0 && IsIconic(hwnd) == 0 } {
            let mut wr: RECT = unsafe { std::mem::zeroed() };
            if unsafe { GetWindowRect(hwnd, &mut wr) } != 0 {
                *st.saved_screen_rect.lock() = Some(wr);
            }
        } else {
            *st.saved_screen_rect.lock() = None;
        }
    }
}

pub(super) fn already_at_fullscreen_bounds(
    hwnd: HWND,
    st: &ShellState,
    b: crate::host::MonitorBounds,
) -> bool {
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
    let (w, h) = (
        i32::try_from(b.width).unwrap_or(i32::MAX),
        i32::try_from(b.height).unwrap_or(i32::MAX),
    );
    wr.left == b.x && wr.top == b.y && (wr.right - wr.left) == w && (wr.bottom - wr.top) == h
}

/// Morphs the single persistent `hwnd` in-place from windowed/maximized Launcher mode to
/// borderless fullscreen Session mode (zero non-client border, game title/icon, live `Gpu`
/// handoff). Runs synchronously on `hwnd`'s owning thread via `WM_APP_MORPH_TO_SESSION`.
pub(super) unsafe fn morph_to_session(hwnd: HWND, st: &ShellState, params: &mut MorphParams) {
    unsafe {
        if GetCapture() == hwnd {
            ReleaseCapture();
        }
    }
    st.events.lock().clear();
    *st.surrogate.lock() = None;

    save_window_placement_if_needed(hwnd, st);

    let b = params.bounds;
    let already_fullscreen = !params.hidden && already_at_fullscreen_bounds(hwnd, st, b);

    // Freeze the last presented Launching frame on DWM and keep DirectComposition active
    // across any SetWindowPos + set_sync_interval until `open_shell_launching` presents the
    // first fullscreen ShellUi frame atomically.
    if let Some(g) = st.gpu.lock().as_ref() {
        g.set_hold_frame(true);
        g.set_transparency(true);
    }

    if !already_fullscreen {
        if unsafe { IsIconic(hwnd) } != 0 {
            unsafe { ShowWindow(hwnd, SW_RESTORE) };
        }
        set_dwm_transitions_disabled(hwnd, true);
        set_window_corner_preference(hwnd, 1); // DWMWCP_DONOTROUND
        let style = if params.hidden {
            COMPOSITOR_STYLE & !WS_VISIBLE
        } else {
            COMPOSITOR_STYLE
        };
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
    let (pp_big, pp_small) = *st.peerparty_icons.lock();
    let new_big = if !params.icon_big.is_null() {
        params.icon_big
    } else {
        pp_big as HICON
    };
    let new_small = if !params.icon_small.is_null() {
        params.icon_small
    } else {
        pp_small as HICON
    };
    unsafe {
        if !new_big.is_null() {
            SendMessageW(hwnd, WM_SETICON, ICON_BIG as WPARAM, new_big as LPARAM);
        }
        if !new_small.is_null() {
            SendMessageW(hwnd, WM_SETICON, ICON_SMALL as WPARAM, new_small as LPARAM);
        }
    }
    let (old_big, old_small) = {
        let mut gi = st.game_icons.lock();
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
    st.set_mode(ShellMode::Session);
    st.launching_ppp_bits.store(0, Ordering::Release);
    st.fullscreen_morphed.store(true, Ordering::Release);
    st.underlay_evicted.raise();
    st.session_restored.clear();
    *st.drag_rect_px.lock() = None;
    params.out_gpu = st.gpu.lock().take();
    params.accepted = true;

    if !already_fullscreen {
        let (w, h) = (
            i32::try_from(b.width).unwrap_or(i32::MAX),
            i32::try_from(b.height).unwrap_or(i32::MAX),
        );
        unsafe {
            if params.hidden {
                SetWindowPos(
                    hwnd,
                    HWND_TOP,
                    b.x,
                    b.y,
                    w,
                    h,
                    SWP_FRAMECHANGED | SWP_NOREDRAW | SWP_HIDEWINDOW | SWP_NOACTIVATE,
                );
                set_dwm_transitions_disabled(hwnd, false);
            } else {
                SetWindowPos(
                    hwnd,
                    HWND_TOP,
                    b.x,
                    b.y,
                    w,
                    h,
                    SWP_FRAMECHANGED | SWP_NOREDRAW | SWP_SHOWWINDOW,
                );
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
pub(super) unsafe fn finish_window_restore(hwnd: HWND, st: &ShellState) {
    st.fullscreen_morphed.store(false, Ordering::Release);
    *st.saved_screen_rect.lock() = None;
    set_window_corner_preference(hwnd, 0); // DWMWCP_DEFAULT
    st.restoring_placement.store(true, Ordering::Release);
    let couch = st.couch.load(Ordering::Relaxed);
    if let Some(mut wp) = st.saved_wp.lock().take() {
        let want_max = wp.showCmd == SW_SHOWMAXIMIZED as u32
            || (wp.showCmd == SW_SHOWMINIMIZED as u32 && (wp.flags & WPF_RESTORETOMAXIMIZED) != 0);
        if wp.showCmd == SW_SHOWMINIMIZED as u32 {
            wp.showCmd = if want_max {
                SW_SHOWMAXIMIZED as u32
            } else {
                SW_SHOWNORMAL as u32
            };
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
            let mut mi: windows_sys::Win32::Graphics::Gdi::MONITORINFO =
                unsafe { std::mem::zeroed() };
            mi.cbSize =
                std::mem::size_of::<windows_sys::Win32::Graphics::Gdi::MONITORINFO>() as u32;
            let hmon = unsafe {
                windows_sys::Win32::Graphics::Gdi::MonitorFromWindow(
                    hwnd,
                    windows_sys::Win32::Graphics::Gdi::MONITOR_DEFAULTTONEAREST,
                )
            };
            let target_rect = workspace_rect_to_screen(wp.rcNormalPosition);
            let target_hmon = unsafe {
                windows_sys::Win32::Graphics::Gdi::MonitorFromRect(
                    &target_rect,
                    windows_sys::Win32::Graphics::Gdi::MONITOR_DEFAULTTONEAREST,
                )
            };
            let got_mi = !hmon.is_null()
                && hmon == target_hmon
                && unsafe { windows_sys::Win32::Graphics::Gdi::GetMonitorInfoW(hmon, &mut mi) }
                    != 0;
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
                let pad = unsafe {
                    windows_sys::Win32::UI::HiDpi::GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
                };
                let fx = unsafe {
                    windows_sys::Win32::UI::HiDpi::GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi)
                } + pad;
                let fy = unsafe {
                    windows_sys::Win32::UI::HiDpi::GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi)
                } + pad;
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
                SetWindowPos(
                    hwnd,
                    std::ptr::null_mut(),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED | SWP_NOREDRAW,
                );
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
                SetWindowPos(
                    hwnd,
                    std::ptr::null_mut(),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED | SWP_NOREDRAW,
                );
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
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                0,
                0,
                0,
                0,
                SWP_NOMOVE
                    | SWP_NOSIZE
                    | SWP_NOZORDER
                    | SWP_FRAMECHANGED
                    | SWP_NOREDRAW
                    | SWP_SHOWWINDOW,
            );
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
pub(super) unsafe fn restore_to_launcher(
    hwnd: HWND,
    st: &ShellState,
    keep_fullscreen: bool,
    defer_geometry: bool,
    returned_gpu: Option<Gpu>,
) {
    st.session_wdata
        .store(std::ptr::null_mut(), Ordering::Release);
    st.set_mode(ShellMode::Launcher);
    st.session_restored.set(!keep_fullscreen);
    *st.drag_rect_px.lock() = None;
    if let Some(g) = returned_gpu {
        *st.gpu.lock() = Some(g);
    }

    let title = wide("PeerParty");
    let (pp_big, pp_small) = *st.peerparty_icons.lock();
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
        let mut gi = st.game_icons.lock();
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
    crate::host::compositor::win::drain_deferred_cursors();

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
        let mut ev = st.events.lock();
        ev.clear();
        ev.push_back(egui::Event::WindowFocused(fg));
    }
    *st.surrogate.lock() = None;
    st.resized.store(true, Ordering::Release);
    st.repaint.store(true, Ordering::Release);
    crate::launch::shell_note(&format!(
        "persistent window restored to launcher: hwnd={:#x} keep_fullscreen={keep_fullscreen} defer_geometry={defer_geometry} dpi={dpi}",
        hwnd as usize
    ));
}

/// Converts a `WINDOWPLACEMENT::rcNormalPosition` (workspace coordinates, offset by the
/// primary monitor's work-area origin when a top/left taskbar is docked) to screen coordinates.
pub(super) fn workspace_rect_to_screen(rc: RECT) -> RECT {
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
pub(super) fn clamp_restore_glide_rect(dst: RECT, monitor: RECT, work: RECT) -> RECT {
    if work.right <= work.left || work.bottom <= work.top {
        return dst;
    }
    let w = dst.right.saturating_sub(dst.left).max(1);
    let h = dst.bottom.saturating_sub(dst.top).max(1);
    let inter_w = dst
        .right
        .min(monitor.right)
        .saturating_sub(dst.left.max(monitor.left))
        .max(0);
    let inter_h = dst
        .bottom
        .min(monitor.bottom)
        .saturating_sub(dst.top.max(monitor.top))
        .max(0);
    let min_w = (w / 4).clamp(1, 120);
    let min_h = (h / 4).clamp(1, 80);
    if inter_w >= min_w && inter_h >= min_h {
        return dst;
    }
    let work_w = work.right.saturating_sub(work.left).max(1);
    let work_h = work.bottom.saturating_sub(work.top).max(1);
    let cw = w.min(work_w);
    let ch = h.min(work_h);
    let left = dst
        .left
        .clamp(work.left, work.right.saturating_sub(cw).max(work.left));
    let top = dst
        .top
        .clamp(work.top, work.bottom.saturating_sub(ch).max(work.top));
    RECT {
        left,
        top,
        right: left.saturating_add(cw),
        bottom: top.saturating_add(ch),
    }
}

pub(super) fn clamp_glide_target_to_surviving_monitor(dst: RECT) -> RECT {
    let hmon = unsafe {
        windows_sys::Win32::Graphics::Gdi::MonitorFromRect(
            &dst,
            windows_sys::Win32::Graphics::Gdi::MONITOR_DEFAULTTONEAREST,
        )
    };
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
pub(super) fn early_morph_swp_flags(already_visible: bool) -> SET_WINDOW_POS_FLAGS {
    let base = SWP_NOZORDER | SWP_FRAMECHANGED | SWP_NOREDRAW | SWP_NOACTIVATE;
    if already_visible {
        base
    } else {
        base | SWP_SHOWWINDOW
    }
}

/// `SetWindowPos` `(hWndInsertAfter, flags)` for the early fullscreen morph. When the
/// window is already visible and in the foreground, placing at `HWND_TOP` (clearing
/// `SWP_NOZORDER`) prompts Windows Shell to demote the taskbar synchronously on the same
/// composition pass instead of a frame later.
pub(super) fn early_morph_swp_target(
    already_visible: bool,
    is_foreground: bool,
) -> (HWND, SET_WINDOW_POS_FLAGS) {
    let flags = early_morph_swp_flags(already_visible);
    if already_visible && is_foreground {
        (HWND_TOP, flags & !SWP_NOZORDER)
    } else {
        (std::ptr::null_mut(), flags)
    }
}
