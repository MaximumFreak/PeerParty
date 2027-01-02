mod cursor;
mod dwm;
mod input;
mod maintain;
mod state;
#[cfg(test)]
mod tests;

use std::path::Path;
use std::sync::atomic::Ordering;

use windows_sys::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{BLACK_BRUSH, GetStockObject, HBRUSH};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use peerparty_display::lifecycle::LifecycleEvent;
use peerparty_display::win_dwm;

pub use cursor::{desired_cursor_at, drain_deferred_cursors, drain_deferred_cursors_except};
#[cfg(test)]
pub(super) use dwm::{PaneState, dialog_spot, pane_labels};
pub(in crate::compositor) use dwm::{PreviewPaneArgs, ShowPaneArgs};
pub use input::handle_session_msg;
pub(super) use input::{ReleaseArgs, drain_input_into, released};
#[cfg(test)]
pub(super) use maintain::dialog_closed_focus;
#[cfg(test)]
pub(super) use state::moved;
pub(super) use state::unpack;
pub use state::{COMPOSITOR_STYLE, HostWindow, WindowData};
pub(in super::super) use state::{ForwardedInput, Held, notify_active, post_close, terminate};

use crate::compositor::MonitorBounds;
use crate::gpu::Gpu;
use cursor::{
    defer_drop_game_cursor, drop_game_cursor, has_borrowed_window, post_borrowed_cursor_update,
    register_borrowed_window, reset_session_pointer_statics, take_game_cursor,
    unregister_borrowed_window,
};
use dwm::dwm;
use input::proc;
use state::{CONFINED_POINTER, HIDE_POINTER, NO_CLICK, compositor_hwnds, extract_icon};

impl HostWindow {
    /// Borrows the main thread's persistent `shell_win` window and its live `Gpu` for
    /// monitor 0, morphing it in-place to borderless fullscreen with the game's title
    /// and icon — zero window hide/recreate and zero D3D11 teardown.
    pub(crate) fn attach_persistent(
        monitor: usize,
        hwnd: HWND,
        bounds: MonitorBounds,
        title: &str,
        exe: &Path,
    ) -> Option<HostWindow> {
        // SAFETY: `hwnd` is checked non-null before querying `IsWindow`.
        if hwnd.is_null() || unsafe { IsWindow(hwnd) } == 0 {
            return None;
        }
        let first_output = compositor_hwnds().lock().is_empty();
        register_borrowed_window(hwnd);
        if first_output {
            reset_session_pointer_statics();
        }
        let title_text = if title.trim().is_empty() {
            "PeerParty"
        } else {
            title.trim()
        };
        let title_w: Vec<u16> = title_text.encode_utf16().chain(Some(0)).collect();
        let hidden =
            std::env::var(peerparty_protocol::env::SESSION_HIDDEN).is_ok_and(|v| v.trim() == "1");
        let wdata_val = WindowData::new(monitor);
        if crate::is_unified_shell_mode() {
            wdata_val.stage_active.store(true, Ordering::Release);
        }
        let wdata = Box::into_raw(Box::new(wdata_val));
        compositor_hwnds().lock().push((hwnd as usize, monitor));
        let icon_big = extract_icon(exe, 32);
        let icon_small = extract_icon(exe, 16);
        let mut params = crate::shell_bridge::MorphParams {
            bounds,
            title: title_w,
            icon_big,
            icon_small,
            wdata: wdata.cast(),
            hidden,
            out_gpu: None,
            accepted: false,
        };
        // SAFETY: `hwnd` is a live `shell_win` window and `params` lives on the stack for the
        // synchronous `SendMessageW` call.
        unsafe {
            SendMessageW(
                hwnd,
                crate::shell_bridge::WM_APP_MORPH_TO_SESSION,
                0,
                &mut params as *mut crate::shell_bridge::MorphParams as LPARAM,
            );
        }
        if !params.accepted {
            unregister_borrowed_window(hwnd);
            compositor_hwnds()
                .lock()
                .retain(|&(h, _)| h != hwnd as usize);
            // SAFETY: `shell_win` rejected ownership, so `wdata`, `icon_big`, and `icon_small`
            // are still exclusively owned here and must be freed.
            unsafe {
                drop(Box::from_raw(wdata));
                if !icon_big.is_null() {
                    DestroyIcon(icon_big);
                }
                if !icon_small.is_null() {
                    DestroyIcon(icon_small);
                }
            }
            return None;
        }
        let gpu = params.out_gpu.take().or_else(|| Gpu::start(hwnd));
        // Ownership of game icons transferred to `shell_win` so they are destroyed
        // safely only after PeerParty's own icons are restored.
        Some(HostWindow::new_with_handles(
            hwnd,
            true,
            false,
            wdata,
            gpu,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        ))
    }

    /// A borderless fullscreen top-level window over `bounds` for `monitor` (secondary
    /// outputs use `WS_EX_TOOLWINDOW` so only the primary output shows on the taskbar).
    pub fn create_for_monitor(
        monitor: usize,
        bounds: MonitorBounds,
        title: &str,
        exe: &Path,
        secondary: bool,
    ) -> Option<HostWindow> {
        static CLASS: std::sync::Once = std::sync::Once::new();
        const CLASS_NAME: &[u16] = &[
            b'p' as u16,
            b'e' as u16,
            b'e' as u16,
            b'r' as u16,
            b'p' as u16,
            b'a' as u16,
            b'r' as u16,
            b't' as u16,
            b'y' as u16,
            b'-' as u16,
            b'c' as u16,
            b'o' as u16,
            b'm' as u16,
            b'p' as u16,
            b'o' as u16,
            b's' as u16,
            b'i' as u16,
            b't' as u16,
            b'o' as u16,
            b'r' as u16,
            0,
        ];
        let title_text = if title.trim().is_empty() {
            "PeerParty"
        } else {
            title.trim()
        };
        let title_w: Vec<u16> = title_text.encode_utf16().chain(Some(0)).collect();
        // SAFETY: Passing null returns the current process executable's module handle.
        let module = unsafe { GetModuleHandleW(std::ptr::null()) };
        CLASS.call_once(|| {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(proc),
                hInstance: module,
                // SAFETY: `IDC_ARROW` is a built-in system cursor with a null module handle.
                hCursor: unsafe { LoadCursorW(std::ptr::null_mut(), IDC_ARROW) },
                // SAFETY: `BLACK_BRUSH` is a built-in stock GDI brush.
                hbrBackground: unsafe { GetStockObject(BLACK_BRUSH) } as HBRUSH,
                lpszClassName: CLASS_NAME.as_ptr(),
                // SAFETY: `WNDCLASSW` is plain-old-data where all zeroes is a valid default.
                ..unsafe { std::mem::zeroed() }
            };
            // SAFETY: `wc` is initialized with a valid NUL-terminated `CLASS_NAME` and `proc`.
            unsafe { RegisterClassW(&wc) };
        });
        let first_output = compositor_hwnds().lock().is_empty();
        if first_output {
            reset_session_pointer_statics();
        }
        let (w, h) = (
            i32::try_from(bounds.width).unwrap_or(i32::MAX),
            i32::try_from(bounds.height).unwrap_or(i32::MAX),
        );
        // A test's session stays out of sight (PEERPARTY_SESSION_HIDDEN).
        let hidden =
            std::env::var(peerparty_protocol::env::SESSION_HIDDEN).is_ok_and(|v| v.trim() == "1");
        let ex_style = if secondary {
            WS_EX_TOOLWINDOW
        } else {
            WS_EX_APPWINDOW
        };
        // SAFETY: `CLASS_NAME` and `title_w` are NUL-terminated UTF-16 and `CLASS_NAME` was registered above.
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                CLASS_NAME.as_ptr(),
                title_w.as_ptr(),
                if hidden {
                    COMPOSITOR_STYLE & !WS_VISIBLE
                } else {
                    COMPOSITOR_STYLE
                },
                bounds.x,
                bounds.y,
                w,
                h,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                module,
                std::ptr::null(),
            )
        };
        if hwnd.is_null() {
            return None;
        }
        let wdata = Box::into_raw(Box::new(WindowData::new(monitor)));
        // SAFETY: `hwnd` is a newly created compositor window; ownership of `wdata` stays with `HostWindow`.
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, wdata as isize) };
        compositor_hwnds().lock().push((hwnd as usize, monitor));
        let icon_big = extract_icon(exe, 32);
        let icon_small = extract_icon(exe, 16);
        // SAFETY: `hwnd` is a live compositor window handle just created above.
        unsafe {
            if !icon_big.is_null() {
                SendMessageW(hwnd, WM_SETICON, ICON_BIG as WPARAM, icon_big as LPARAM);
            }
            if !icon_small.is_null() {
                SendMessageW(hwnd, WM_SETICON, ICON_SMALL as WPARAM, icon_small as LPARAM);
            }
            if hidden {
                SetWindowPos(
                    hwnd,
                    HWND_TOP,
                    bounds.x,
                    bounds.y,
                    w,
                    h,
                    SWP_FRAMECHANGED | SWP_NOACTIVATE,
                );
                if !secondary {
                    eprintln!(
                        "peerparty: session: its window is hidden (PEERPARTY_SESSION_HIDDEN=1)"
                    );
                }
            } else if secondary {
                SetWindowPos(
                    hwnd,
                    HWND_TOP,
                    bounds.x,
                    bounds.y,
                    w,
                    h,
                    SWP_FRAMECHANGED | SWP_SHOWWINDOW | SWP_NOACTIVATE,
                );
            } else {
                SetWindowPos(
                    hwnd,
                    HWND_TOP,
                    bounds.x,
                    bounds.y,
                    w,
                    h,
                    SWP_FRAMECHANGED | SWP_SHOWWINDOW,
                );
                SetForegroundWindow(hwnd);
            }
        }
        let gpu = Gpu::start(hwnd);
        Some(HostWindow::new_with_handles(
            hwnd, false, secondary, wdata, gpu, icon_big, icon_small,
        ))
    }

    fn new_with_handles(
        hwnd: HWND,
        borrowed: bool,
        is_secondary: bool,
        wdata: *mut WindowData,
        gpu: Option<Gpu>,
        icon_big: HICON,
        icon_small: HICON,
    ) -> HostWindow {
        HostWindow {
            hwnd,
            borrowed,
            is_secondary,
            parent_minimized: false,
            wdata,
            shown: Vec::new(),
            gpu,
            dwm_mode: false,
            surface_failed: Vec::new(),
            surfaces: Vec::new(),
            pane_inputs: Vec::new(),
            pane_toasts: Vec::new(),
            pane_huds: Vec::new(),
            hidden_for_minimize: false,
            icon_big,
            icon_small,
            cursor_screen: Vec::new(),
            last_move_posted: Vec::new(),
            last_move_at: Vec::new(),
            confined: None,
            display: Vec::new(),
            pressed: Vec::new(),
            notes: Vec::new(),
            upscale: true,
            dialogs_checked: None,
            dialogs: Vec::new(),
            dialogs_sunk: 0,
            copy_front: None,
            docked_at: None,
            docked: 0,
            reclaimed: 0,
            stage_transform: None,
            panes_dirty: true,
            transparency_dirty: true,
            last_gpu_state_rev: u64::MAX,
            last_label_sig: u64::MAX,
            last_fg: 0,
            zorder_checked_at: None,
            active_pids_scratch: Vec::new(),
            alive_dialogs_scratch: Vec::new(),
            changed_updates_scratch: Vec::new(),
            last_clip: None,
            last_cursor_key: (0, 0),
            last_cursor_epoch: u64::MAX,
        }
    }

    fn restore_shown_windows(&mut self) {
        for s in self.shown.drain(..).flatten() {
            if s.thumbnail != 0
                && let Some(dwm) = dwm()
            {
                // SAFETY: `s.thumbnail` is a registered non-zero DWM thumbnail handle owned by `s`.
                unsafe { (dwm.unregister)(s.thumbnail) };
            }
            // A game still running gets its window back as it was: its frame, its
            // taskbar button, shown (it ends up on its own if the session's window
            // goes first).
            let src = s.source as HWND;
            // SAFETY: `IsWindow` and `IsHungAppWindow` safely accept any HWND.
            if unsafe { IsWindow(src) } != 0 && unsafe { IsHungAppWindow(src) } == 0 {
                // SAFETY: `src` is a live, non-hung game window handle.
                unsafe {
                    // `s.style.1` may already carry `WS_EX_TOOLWINDOW` from the hook's
                    // `CreateWindowEx` containment: always clear it and toggle visibility
                    // so Windows Shell restores the game's taskbar button.
                    let want_ex =
                        (s.style.1 & !(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE)) | WS_EX_APPWINDOW;
                    let visible = IsWindowVisible(src) != 0;
                    if visible {
                        ShowWindowAsync(src, SW_HIDE);
                    }
                    SetWindowLongW(src, GWL_STYLE, s.style.0 as i32);
                    SetWindowLongW(src, GWL_EXSTYLE, want_ex as i32);
                    SetWindowPos(
                        src,
                        std::ptr::null_mut(),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE
                            | SWP_NOSIZE
                            | SWP_NOZORDER
                            | SWP_NOACTIVATE
                            | SWP_FRAMECHANGED
                            | SWP_ASYNCWINDOWPOS,
                    );
                    ShowWindowAsync(src, SW_SHOWNOACTIVATE);
                }
            }
        }
    }

    /// Clears this output's `focused_dest` when focus is on another monitor.
    pub fn clear_focused_dest(&mut self) {
        for slot in &self.data().focused_dest {
            slot.store(0, Ordering::Relaxed);
        }
        if self.confined.take().is_some() {
            self.last_clip = None;
            // SAFETY: Passing null to `ClipCursor` releases any active cursor confinement.
            unsafe { ClipCursor(std::ptr::null()) };
        }
    }

    /// Enables or disables CAS sharpening for upscaled panes.
    pub fn set_upscale(&mut self, on: bool) {
        if self.upscale != on {
            self.upscale = on;
            self.panes_dirty = true;
            // Only push when panes already exist so startup `set_quality` never clears
            // `Gpu::hold_frame` before `open_shell_launching()` presents.
            if !self.shown.is_empty() || !self.surfaces.is_empty() || !self.display.is_empty() {
                self.push_panes();
            }
        }
    }

    /// Sets the GPU swap-chain VSync interval (`0` = unsynced, `1..=4` = divisor).
    pub fn set_sync_interval(&mut self, interval: u8) {
        if let Some(gpu) = &self.gpu {
            gpu.set_sync_interval(interval);
        }
    }

    /// Returns and clears whether a `WM_DISPLAYCHANGE` notification was received.
    pub fn take_display_changed(&mut self) -> bool {
        let changed = self.data().display_changed.swap(false, Ordering::AcqRel);
        if changed && let Some(gpu) = &self.gpu {
            gpu.notify_display_changed();
        }
        changed
    }

    /// Returns whether this compositor window is currently minimized.
    pub fn is_minimized(&self) -> bool {
        // SAFETY: `self.hwnd` is a live compositor window handle.
        unsafe { IsIconic(self.hwnd) != 0 }
    }

    /// Mirrors Monitor 0's minimized state into a secondary output window.
    pub fn set_parent_minimized(&mut self, minimized: bool) {
        self.parent_minimized = minimized;
    }

    /// Moves and resizes this compositor window to `bounds` without activating it.
    pub fn move_to_bounds(&mut self, bounds: MonitorBounds) {
        // SAFETY: `self.hwnd` is a live compositor window handle.
        unsafe {
            SetWindowPos(
                self.hwnd,
                HWND_TOP,
                bounds.x,
                bounds.y,
                bounds.width.max(1) as i32,
                bounds.height.max(1) as i32,
                SWP_NOACTIVATE,
            );
        }
    }

    /// Returns the adopted game window handle for pane `i`, if any.
    pub fn source_hwnd(&self, i: usize) -> Option<isize> {
        self.shown
            .get(i)
            .and_then(|s| s.as_ref())
            .map(|s| s.source as isize)
            .filter(|&h| h != 0)
    }

    /// The client area on screen, with the window's monitor's DPI.
    pub fn client_bounds(&self) -> Option<MonitorBounds> {
        // Minimized, the window is parked off screen with no client area: panes of
        // 0x0 would let every copy out of its pane until it's restored (a game going
        // fullscreen meanwhile sizes itself to the whole monitor, or changes its mode).
        let (x, y, width, height, dpi) = win_dwm::client_screen_bounds(self.hwnd)?;
        Some(MonitorBounds {
            x,
            y,
            width,
            height,
            dpi,
        })
    }

    /// Whether it was resized or moved since the last look.
    pub fn take_resized(&mut self) -> Option<()> {
        self.data()
            .resized
            .swap(false, Ordering::AcqRel)
            .then_some(())
    }

    /// The last click since the last look.
    pub fn take_click(&mut self) -> Option<(i32, i32)> {
        unpack(self.data().click.swap(NO_CLICK, Ordering::AcqRel))
    }

    /// Returns and clears whether the user requested closing this compositor window.
    pub fn take_close_requested(&mut self) -> bool {
        self.data().close_requested.swap(false, Ordering::AcqRel)
    }
}

impl Drop for HostWindow {
    fn drop(&mut self) {
        if self.confined.is_some() {
            // SAFETY: Passing null to `ClipCursor` releases any active cursor confinement.
            unsafe { ClipCursor(std::ptr::null()) };
        }
        let last_output = {
            let mut list = compositor_hwnds().lock();
            list.retain(|&(h, _)| h != self.hwnd as usize);
            list.is_empty()
        };
        if last_output {
            HIDE_POINTER.store(false, Ordering::Relaxed);
            CONFINED_POINTER.store(false, Ordering::Relaxed);
            if let Some(old) = take_game_cursor(0, 0, None) {
                if self.borrowed || has_borrowed_window() {
                    defer_drop_game_cursor(old);
                    if !self.borrowed && old != 0 {
                        post_borrowed_cursor_update();
                    }
                } else {
                    // SAFETY: `IDC_ARROW` is a built-in system cursor loaded with a null module handle.
                    unsafe { SetCursor(LoadCursorW(std::ptr::null_mut(), IDC_ARROW)) };
                    drop_game_cursor(old);
                }
            }
        }
        if self.borrowed {
            // Keep the persistent window and its live `Gpu` alive: reset session panes
            // and overlay state, restore surviving game windows, and hand `Gpu` back to
            // `shell_win` synchronously before freeing `self.wdata`.
            if let Some(g) = self.gpu.as_ref() {
                g.reset_for_idle();
            }
            self.restore_shown_windows();
            self.data().shell_cursor.store(0, Ordering::Relaxed);
            self.data()
                .overlay_owns_pointer
                .store(false, Ordering::Relaxed);
            self.data()
                .lifecycle
                .transition(LifecycleEvent::SetOverlayActive(false));
            self.data()
                .idle_hide_pointer
                .store(false, Ordering::Relaxed);
            let mut params = crate::shell_bridge::RestoreParams {
                gpu: self.gpu.take(),
                keep_fullscreen: crate::has_pending_split_switch(),
                defer_geometry: true,
            };
            // SAFETY: `self.hwnd` is a live borrowed `shell_win` HWND and `params` lives on the
            // stack for the synchronous `SendMessageW` call.
            unsafe {
                SendMessageW(
                    self.hwnd,
                    crate::shell_bridge::WM_APP_RESTORE_TO_SHELL,
                    0,
                    &mut params as *mut crate::shell_bridge::RestoreParams as LPARAM,
                );
            }
            // If `SendMessageW` couldn't deliver (window already gone), drop `params.gpu` cleanly.
            drop(params.gpu.take());
            // SAFETY: `IsWindow` safely accepts any HWND.
            if unsafe { IsWindow(self.hwnd) } == 0 {
                drain_deferred_cursors();
            }
            unregister_borrowed_window(self.hwnd);
            // SAFETY: `shell_win` released its borrow of `self.wdata` in `WM_APP_RESTORE_TO_SHELL`;
            // we own the unique allocation and null it out after freeing.
            unsafe {
                if !self.wdata.is_null() {
                    drop(Box::from_raw(self.wdata));
                    self.wdata = std::ptr::null_mut();
                }
            }
            return;
        }
        // The drawing thread goes before the window it draws in; one that won't stop
        // keeps the window (hidden), rather than presenting to a destroyed one.
        let stopped = self.gpu.as_mut().is_none_or(|g| g.stop());
        self.gpu = None;
        self.restore_shown_windows();
        // SAFETY: `self.hwnd` is owned by this `HostWindow`; clearing `GWLP_USERDATA` prevents
        // any later message from dereferencing `self.wdata` before freeing it and the owned icons.
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            if stopped {
                DestroyWindow(self.hwnd);
            } else {
                ShowWindow(self.hwnd, SW_HIDE);
            }
            if !self.wdata.is_null() {
                drop(Box::from_raw(self.wdata));
                self.wdata = std::ptr::null_mut();
            }
            if !self.icon_big.is_null() {
                DestroyIcon(self.icon_big);
            }
            if !self.icon_small.is_null() {
                DestroyIcon(self.icon_small);
            }
        }
    }
}
