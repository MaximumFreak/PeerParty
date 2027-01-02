use std::sync::Arc;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::dwm::{PaneState, contain_window, dialog_spot, is_above, keep_behind, pane_labels};
use super::state::{
    HostWindow, client_size, is_peer_compositor, primary_compositor_hwnd, restore_dialog_focus,
};
use crate::compositor::{HIDDEN, MonitorBounds, PaneRect};
use crate::instance::InstanceConn;
use peerparty_display::desktop;

/// Decides where foreground focus should go after one or more tracked game dialogs
/// closed: to the first remaining open dialog `(hwnd, Some(pane))`, or back to the
/// compositor `(compositor, None)` once the last dialog closes. Never steals focus from
/// an unrelated app (`!fg_orphaned`).
pub(in super::super) fn dialog_closed_focus(
    had: &[usize],
    alive: &[(usize, usize)],
    fg: usize,
    fg_orphaned: bool,
    compositor: usize,
) -> Option<(usize, Option<usize>)> {
    let any_closed = had.iter().any(|d| !alive.iter().any(|(_, a)| a == d));
    if !any_closed {
        return None;
    }
    if let Some(&(pane, next)) = alive.first() {
        if alive.iter().any(|(_, a)| *a == fg) {
            return None;
        }
        if fg_orphaned || fg == compositor {
            return Some((next, Some(pane)));
        }
        return None;
    }
    if fg != compositor && fg_orphaned {
        Some((compositor, None))
    } else {
        None
    }
}

/// Whether foreground window `fg` is an orphaned focus target after a modal dialog
/// dismissed: no window (`NULL`), one of our own game copies' windows, or the Windows
/// desktop/taskbar (`Progman`, `WorkerW`, `Shell_TrayWnd` — not a File Explorer window).
fn is_orphaned_foreground(fg: HWND, instances: &[InstanceConn]) -> (bool, bool) {
    if fg.is_null() {
        return (true, false);
    }
    let mut pid = 0u32;
    // SAFETY: `fg` was checked non-null and `&mut pid` is a valid writable `u32`.
    unsafe { GetWindowThreadProcessId(fg, &mut pid) };
    if pid != 0
        && instances
            .iter()
            .any(|inst| !inst.is_gone() && inst.pid == pid)
    {
        return (true, true);
    }
    let mut cls = [0u16; 64];
    // SAFETY: `cls` is a valid writable UTF-16 buffer of length `cls.len()`.
    let n = unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::GetClassNameW(
            fg,
            cls.as_mut_ptr(),
            cls.len() as i32,
        )
    }
    .max(0) as usize;
    let cls_slice = cls.get(..n).unwrap_or(&cls);
    let desktop = [
        "Progman",
        "WorkerW",
        "Shell_TrayWnd",
        "Shell_SecondaryTrayWnd",
    ]
    .iter()
    .any(|name| {
        cls_slice.len() == name.len()
            && cls_slice
                .iter()
                .zip(name.bytes())
                .all(|(&u, b)| u == u16::from(b))
    });
    (desktop, false)
}

/// The window Windows would activate were `fg` to go: the next one down that's shown,
/// enabled and can be activated (not a tool window, as the games' windows in their
/// panes are), at most 256 looked at.
fn next_activated_below(fg: HWND) -> HWND {
    // SAFETY: `GetWindow` accepts any HWND and returns null at the end of the Z-order chain.
    let mut cur = unsafe { GetWindow(fg, GW_HWNDNEXT) };
    for _ in 0..256 {
        if cur.is_null() {
            break;
        }
        // SAFETY: `cur` is a non-null HWND returned by `GetWindow`.
        let style = unsafe { GetWindowLongW(cur, GWL_STYLE) } as u32;
        // SAFETY: `cur` is a non-null HWND returned by `GetWindow`.
        let ex = unsafe { GetWindowLongW(cur, GWL_EXSTYLE) } as u32;
        // SAFETY: `cur` is a non-null HWND returned by `GetWindow`.
        if unsafe { IsWindowVisible(cur) } != 0
            && style & WS_DISABLED == 0
            && ex & (WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW) == 0
        {
            return cur;
        }
        // SAFETY: `cur` is a non-null HWND returned by the previous iteration's `GetWindow`.
        cur = unsafe { GetWindow(cur, GW_HWNDNEXT) };
    }
    std::ptr::null_mut()
}

/// A mouse button, Alt or a Windows key is down: the player may be switching programs.
fn user_switching() -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, VK_LBUTTON, VK_LWIN, VK_MBUTTON, VK_MENU, VK_RBUTTON, VK_RWIN,
    };
    [
        VK_LBUTTON, VK_RBUTTON, VK_MBUTTON, VK_MENU, VK_LWIN, VK_RWIN,
    ]
    .iter()
    // SAFETY: `GetAsyncKeyState` accepts any virtual-key code with no preconditions.
    .any(|&k| unsafe { GetAsyncKeyState(i32::from(k)) } as u16 & 0x8000 != 0)
}

impl HostWindow {
    /// Periodic maintenance: syncs hide/show with compositor minimize, restores any
    /// game windows minimized by Win+D, keeps game windows behind the compositor,
    /// does one 1-second grace re-containment, and updates aspect-fitted thumbnails.
    pub fn maintain(
        &mut self,
        bounds: MonitorBounds,
        instances: &[InstanceConn],
        waiting: &[PaneRect],
    ) {
        // SAFETY: `self.hwnd` is a live compositor window handle.
        let minimized = unsafe { IsIconic(self.hwnd) } != 0 || self.parent_minimized;
        if minimized != self.hidden_for_minimize {
            self.hidden_for_minimize = minimized;
            self.data().lifecycle.transition(if minimized {
                peerparty_display::lifecycle::LifecycleEvent::Minimize
            } else {
                peerparty_display::lifecycle::LifecycleEvent::RestoreFromMinimize
            });
            if self.is_secondary {
                // SAFETY: `self.hwnd` is a live compositor window handle.
                unsafe {
                    ShowWindowAsync(
                        self.hwnd,
                        if minimized {
                            SW_HIDE
                        } else {
                            SW_SHOWNOACTIVATE
                        },
                    )
                };
            } else {
                for inst in instances.iter().filter(|inst| !inst.is_gone()) {
                    peerparty_rt::logging::note_for_slot(
                        inst.pid,
                        Some(inst.spec.slot),
                        if minimized {
                            "session: the window was minimized: the games' windows are hidden and keep their panes"
                        } else {
                            "session: the window was restored: the games' windows are shown in their panes again"
                        },
                    );
                }
            }
            for s in self.shown.iter().flatten() {
                if minimized {
                    // SAFETY: `s.source` is a tracked game window handle; `ShowWindowAsync` ignores invalid handles.
                    unsafe { ShowWindowAsync(s.source as HWND, SW_HIDE) };
                } else {
                    contain_window(self.hwnd, s.source as HWND, s.layout_pane, bounds, false);
                }
            }
        }
        if minimized {
            return;
        }
        let now = Instant::now();
        // SAFETY: `GetForegroundWindow` takes no arguments and may return null.
        let fg_hwnd = unsafe { GetForegroundWindow() };
        let fg = fg_hwnd as usize;
        let fg_changed = fg != self.last_fg;
        self.last_fg = fg;
        let periodic_z = self
            .zorder_checked_at
            .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_millis(250));
        if periodic_z {
            self.zorder_checked_at = Some(now);
        }
        let peer_front = is_peer_compositor(fg);
        for i in 0..self.shown.len() {
            let Some(s) = self.shown.get_mut(i).and_then(Option::as_mut) else {
                continue;
            };
            let src = s.source as HWND;
            let mut force_thumb = false;
            let mut checked_hidden: Option<bool> = None;
            // Win+D can minimize background game windows without firing WM_SIZE on
            // us. Put back only while any session compositor window is in front:
            // secondary outputs are WS_EX_TOOLWINDOW created with SWP_NOACTIVATE, so
            // foreground normally stays on Monitor 0.
            if peer_front {
                // SAFETY: `IsIconic` and `IsWindowVisible` safely accept any HWND.
                let hidden = unsafe { IsIconic(src) != 0 || IsWindowVisible(src) == 0 };
                checked_hidden = Some(hidden);
                if hidden {
                    contain_window(self.hwnd, src, s.layout_pane, bounds, false);
                    force_thumb = true;
                }
            }
            if !force_thumb
                && !s.grace_retried
                && now.saturating_duration_since(s.adopted_at) >= Duration::from_secs(1)
            {
                let hidden = checked_hidden.unwrap_or_else(|| {
                    // SAFETY: `IsIconic` and `IsWindowVisible` safely accept any HWND.
                    unsafe { IsIconic(src) != 0 || IsWindowVisible(src) == 0 }
                });
                if !hidden {
                    s.grace_retried = true;
                    let (cw, ch) = client_size(src);
                    // SAFETY: `src` is a tracked game window handle; `GetWindowLongW` returns 0 on failure.
                    let ex = unsafe { GetWindowLongW(src, GWL_EXSTYLE) } as u32;
                    let needs_style = (ex & WS_EX_TOOLWINDOW) == 0 || (ex & WS_EX_APPWINDOW) != 0;
                    // Don't stretch a game window away from its own GPU backbuffer (for
                    // example an exclusive-fullscreen game running at a lower resolution
                    // inside the pane): keeping client == backbuffer keeps mouse
                    // coordinates 1:1 with the game's UI.
                    let matches_vp = instances
                        .get(i)
                        .and_then(|inst| inst.viewport.as_ref())
                        .is_some_and(|v| {
                            v.width > 0 && v.height > 0 && cw == v.width && ch == v.height
                        });
                    let wrong_size = s.layout_pane.width > 0
                        && s.layout_pane.height > 0
                        && (cw != s.layout_pane.width || ch != s.layout_pane.height)
                        && !matches_vp;
                    if needs_style || wrong_size {
                        contain_window(self.hwnd, src, s.layout_pane, bounds, false);
                        force_thumb = true;
                    }
                }
            }
            let check_zorder = fg_changed
                || periodic_z
                || now.saturating_duration_since(s.adopted_at) < Duration::from_secs(3);
            keep_behind(self.hwnd, src, bounds, fg as HWND, check_zorder);
            let display_pane = s.display_pane;
            let vp = instances
                .get(i)
                .and_then(|inst| inst.viewport.as_ref())
                .map(|v| (v.width, v.height));
            self.update(i, display_pane, vp, force_thumb, true);
        }
        if self.pane_inputs.len() != instances.len() {
            self.pane_inputs.resize(instances.len(), None);
            self.panes_dirty = true;
        }
        for (slot, inst) in self.pane_inputs.iter_mut().zip(instances.iter()) {
            let next = inst.input.as_ref().map(|b| b.mapping());
            let same = match (&*slot, &next) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            };
            if !same {
                *slot = next;
                self.panes_dirty = true;
            }
        }
        let gpu_rev = self.gpu.as_ref().map_or(0, crate::gpu::Gpu::state_rev);
        if self.panes_dirty || gpu_rev != self.last_gpu_state_rev {
            self.push_panes();
        }
        self.label_panes(instances, waiting);
        if !self.place_dialogs(bounds, instances, fg_hwnd, peer_front) {
            self.keep_session_next(instances, fg_hwnd, peer_front);
        }
    }

    /// A copy's own window in front that isn't its pane's (a splash screen, a launcher
    /// window): the session's window goes just under it. When the window in front
    /// closes or hides, Windows activates the next window down that can be activated,
    /// and the games' windows in their panes can't be: without this, that could be
    /// whatever program was behind the session (a folder window, an editor), and every
    /// game lost the keyboard. Should another program still get the foreground as the
    /// copy's window went, with no mouse button, Alt or Windows key down, the session's
    /// window takes it back. A program the player switches to doesn't follow a copy's
    /// window going, so it's never taken from; nor is a copy's window in front.
    fn keep_session_next(&mut self, instances: &[InstanceConn], fg: HWND, peer_front: bool) {
        // Secondary WS_EX_TOOLWINDOW outputs never own taskbar focus; let Monitor 0
        // manage session foreground transitions cleanly.
        if self.is_secondary {
            return;
        }
        if peer_front {
            self.copy_front = None;
            return;
        }
        // Windows picks the next window a moment after the last one goes.
        if fg.is_null() {
            return;
        }
        let mut pid = 0u32;
        // SAFETY: `fg` was checked non-null and `&mut pid` is a valid writable `u32`.
        unsafe { GetWindowThreadProcessId(fg, &mut pid) };
        if let Some(k) = instances.iter().position(|i| !i.is_gone() && i.pid == pid) {
            // A pane's own window is given the foreground back by `keep_behind`, a
            // dialog box is looked after by `place_dialogs`.
            let source = self.shown.iter().flatten().any(|s| s.source as HWND == fg);
            // SAFETY: `fg` is non-null.
            if source || desktop::is_dialog(fg) || unsafe { IsWindowVisible(fg) } == 0 {
                self.copy_front = None;
                return;
            }
            let new = self.copy_front.is_none_or(|(h, ..)| h != fg as usize);
            self.copy_front = Some((fg as usize, k, Instant::now()));
            let due = new
                || self
                    .docked_at
                    .is_none_or(|t| t.elapsed() >= Duration::from_secs(1));
            if due && next_activated_below(fg) != self.hwnd {
                self.docked_at = Some(Instant::now());
                // Put under a topmost window, the session's would be made topmost too:
                // it goes to the top of the others instead, under every topmost one.
                // SAFETY: `fg` is non-null.
                let topmost =
                    unsafe { GetWindowLongW(fg, GWL_EXSTYLE) } as u32 & WS_EX_TOPMOST != 0;
                let after = if topmost { HWND_TOP } else { fg };
                // SAFETY: `self.hwnd` is a live compositor window handle and `after` is `HWND_TOP` or non-null `fg`.
                unsafe {
                    SetWindowPos(
                        self.hwnd,
                        after,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    )
                };
                self.docked += 1;
                if self.docked <= 5 {
                    self.notes.push((
                        k,
                        format!(
                            "session: player {}'s window 0x{:x} is in front and isn't its pane's (a splash screen, say): the session's window went just under it, so it gets the foreground when that window goes ({} time(s))",
                            k + 1,
                            fg as usize,
                            self.docked
                        ),
                    ));
                }
            }
            return;
        }
        let Some((h, k, seen)) = self.copy_front.take() else {
            return;
        };
        let h = h as HWND;
        // SAFETY: `IsWindow`, `IsWindowVisible`, and `IsIconic` safely accept any HWND.
        let went = unsafe { IsWindow(h) == 0 || IsWindowVisible(h) == 0 || IsIconic(h) != 0 };
        if !went
            || seen.elapsed() > Duration::from_millis(1500)
            || instances.get(k).is_none_or(|i| i.is_gone())
            || user_switching()
        {
            return;
        }
        // SAFETY: `self.hwnd` is a live compositor window handle.
        let ok = unsafe { SetForegroundWindow(self.hwnd) } != 0;
        self.reclaimed += 1;
        if self.reclaimed <= 5 {
            let who = peerparty_rt::os::process_exe(pid)
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                .unwrap_or_else(|| "another program".into());
            self.notes.push((
                k,
                format!(
                    "session: player {}'s window in front went and Windows put {who} in front: {}",
                    k + 1,
                    if ok {
                        "the session's window took the foreground back"
                    } else {
                        "taking it back for the session's window failed (Windows refused)"
                    }
                ),
            ));
        }
    }

    /// A copy's dialog boxes (a start-up prompt, a message box) aren't the game: they
    /// stay their own size, centred over the copy's pane and above the session's
    /// window, so the player answers them with the real mouse and keyboard. Looked for
    /// every 100 ms while dialogs are open, 250 ms during startup or while a game
    /// window is in front, and 1500 ms otherwise. Returns `true` when foreground focus
    /// was restored.
    fn place_dialogs(
        &mut self,
        bounds: MonitorBounds,
        instances: &[InstanceConn],
        fg: HWND,
        peer_front: bool,
    ) -> bool {
        let interval = if !self.dialogs.is_empty() {
            Duration::from_millis(100)
        } else {
            let mut fg_pid = 0u32;
            if !fg.is_null() {
                // SAFETY: `fg` was checked non-null and `&mut fg_pid` is a valid writable `u32`.
                unsafe { GetWindowThreadProcessId(fg, &mut fg_pid) };
            }
            let startup_or_game_fg = instances.iter().enumerate().any(|(i, inst)| {
                if inst.is_gone()
                    || inst.pid == 0
                    || self
                        .display
                        .get(i)
                        .is_none_or(|d| d.0.width == 0 || d.0.height == 0)
                {
                    return false;
                }
                if fg_pid != 0 && inst.pid == fg_pid {
                    return true;
                }
                self.shown
                    .get(i)
                    .and_then(Option::as_ref)
                    .is_none_or(|s| s.adopted_at.elapsed() < Duration::from_secs(10))
            });
            if startup_or_game_fg {
                Duration::from_millis(250)
            } else {
                Duration::from_millis(1500)
            }
        };
        if self.dialogs_checked.is_some_and(|t| t.elapsed() < interval) {
            return false;
        }
        self.dialogs_checked = Some(Instant::now());
        self.active_pids_scratch.clear();
        for (i, inst) in instances.iter().enumerate() {
            if !inst.is_gone()
                && inst.pid != 0
                && self
                    .display
                    .get(i)
                    .is_some_and(|d| d.0.width > 0 && d.0.height > 0)
            {
                self.active_pids_scratch.push(inst.pid);
            }
        }
        let all_dialogs = desktop::dialogs_for_pids(&self.active_pids_scratch);
        self.alive_dialogs_scratch.clear();
        for (i, inst) in instances.iter().enumerate() {
            if inst.is_gone() {
                continue;
            }
            let Some(&(pane, ..)) = self
                .display
                .get(i)
                .filter(|d| d.0.width > 0 && d.0.height > 0)
            else {
                continue;
            };
            for &(_, d) in all_dialogs.iter().filter(|(p, _)| *p == inst.pid) {
                self.alive_dialogs_scratch.push((i, d as usize));
                // SAFETY: `RECT` is plain-old-data where all zeroes is a valid initial value.
                let mut r: RECT = unsafe { std::mem::zeroed() };
                // SAFETY: `d` is a dialog HWND returned by `dialogs_for_pids` and `&mut r` is valid.
                if unsafe { GetWindowRect(d, &mut r) } == 0 {
                    continue;
                }
                let (w, h) = (r.right - r.left, r.bottom - r.top);
                let (x, y) = dialog_spot(pane, (w, h));
                let (x, y) = (bounds.x.saturating_add(x), bounds.y.saturating_add(y));
                let above = is_above(d, self.hwnd);
                if (r.left, r.top) != (x, y) || !above {
                    // SAFETY: `d` is a dialog HWND; `SetWindowPos` safely ignores closed handles.
                    unsafe {
                        SetWindowPos(
                            d,
                            HWND_TOP,
                            x,
                            y,
                            0,
                            0,
                            SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_ASYNCWINDOWPOS,
                        );
                    }
                }
                // Windows doesn't let another program's window be raised over the
                // active one (the session's, once a pane is clicked): the session's
                // window goes just under the dialog instead, still active.
                if !above && peer_front {
                    // SAFETY: `self.hwnd` is a live compositor window handle and `d` is a dialog HWND.
                    unsafe {
                        SetWindowPos(
                            self.hwnd,
                            d,
                            0,
                            0,
                            0,
                            0,
                            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                        )
                    };
                    self.dialogs_sunk += 1;
                    if self.dialogs_sunk <= 5 {
                        let line = format!(
                            "session: player {}'s dialog box was under the session's window: the window went under it ({} time(s))",
                            i + 1,
                            self.dialogs_sunk
                        );
                        self.notes.push((i, line));
                    }
                }
                if !self.dialogs.contains(&(d as usize)) {
                    let mut title = [0u16; 128];
                    // SAFETY: `title` is a valid writable UTF-16 buffer of length `title.len()`.
                    let n = unsafe { GetWindowTextW(d, title.as_mut_ptr(), title.len() as i32) }
                        .max(0) as usize;
                    self.notes.push((
                        i,
                        format!(
                            "session: player {}'s game shows a dialog box {:?} ({w}x{h}): centred over its pane, above the session's window, for the player to answer",
                            i + 1,
                            String::from_utf16_lossy(title.get(..n).unwrap_or(&title))
                        ),
                    ));
                }
            }
        }
        let mut restored_focus = false;
        if !self.dialogs.is_empty() {
            let (fg_orphaned, own_game) = is_orphaned_foreground(fg, instances);
            let focus_hwnd = if self.is_secondary {
                primary_compositor_hwnd().unwrap_or(self.hwnd as usize)
            } else {
                self.hwnd as usize
            };
            if let Some((target, next_pane)) = dialog_closed_focus(
                &self.dialogs,
                &self.alive_dialogs_scratch,
                fg as usize,
                fg_orphaned,
                focus_hwnd,
            ) {
                restore_dialog_focus(target as HWND, fg, own_game);
                restored_focus = true;
                match next_pane {
                    Some(p) => self.notes.push((p, format!("session: startup dialog closed; focusing player {}'s remaining dialog box", p + 1))),
                    None => self.notes.push((0, "session: startup dialog closed; restored focus to the session's window".into())),
                }
            }
        }
        self.dialogs.clear();
        self.dialogs
            .extend(self.alive_dialogs_scratch.iter().map(|&(_, h)| h));
        restored_focus
    }

    /// Says in each empty pane what's going on there (`pane_labels`), repainted when
    /// that changes, and in the copy's log.
    fn label_panes(&mut self, instances: &[InstanceConn], waiting: &[PaneRect]) {
        let mut sig = 0xcbf2_9ce4_8422_2325u64;
        let mut mix = |v: u64| {
            sig ^= v;
            sig = sig.wrapping_mul(0x0100_0000_01b3);
        };
        mix(self
            .gpu
            .as_ref()
            .map_or(u64::MAX, crate::gpu::Gpu::state_rev));
        mix(u64::from(self.gpu.is_some()));
        mix(u64::from(self.dwm_mode));
        mix(instances.len() as u64);
        for (i, inst) in instances.iter().enumerate() {
            let pane = self.display.get(i).map(|d| d.0).unwrap_or(HIDDEN);
            let shown = self.shown.get(i).and_then(Option::as_ref);
            let flags = u64::from(inst.is_gone())
                | (u64::from(shown.is_some()) << 1)
                | (u64::from(shown.is_some_and(|s| s.drawn)) << 2)
                | (u64::from(self.surface_failed.get(i).copied().unwrap_or(false)) << 3);
            mix(flags);
            mix(((pane.x as u32) as u64) | (((pane.y as u32) as u64) << 32));
            mix((pane.width as u64) | ((pane.height as u64) << 32));
        }
        mix(waiting.len() as u64);
        for p in waiting {
            mix(((p.x as u32) as u64) | (((p.y as u32) as u64) << 32));
            mix((p.width as u64) | ((p.height as u64) << 32));
        }
        if sig == self.last_label_sig {
            return;
        }
        self.last_label_sig = sig;
        let mut state: Vec<(PaneRect, PaneState)> = (0..instances.len())
            .map(|i| {
                let pane = self.display.get(i).map(|d| d.0).unwrap_or(HIDDEN);
                let shown = self.shown.get(i).and_then(Option::as_ref);
                let window = shown.is_some();
                let drawn =
                    shown.is_some_and(|s| s.drawn) || self.gpu.as_ref().is_some_and(|g| g.live(i));
                let what = if instances.get(i).is_none_or(InstanceConn::is_gone) {
                    PaneState::Closed
                } else if drawn || (self.pane_allows_dwm(i) && window) {
                    PaneState::Game
                } else {
                    PaneState::Starting
                };
                (pane, what)
            })
            .collect();
        state.extend(waiting.iter().map(|&p| (p, PaneState::Waiting)));
        let labels = pane_labels(&state);
        let mut new_notes = Vec::new();
        {
            let mut held = self.data().labels.lock();
            if *held == labels {
                return;
            }
            for (i, _, text) in &labels {
                if !held.iter().any(|(j, _, t)| j == i && t == text) {
                    new_notes.push((
                        *i,
                        format!(
                            "session: player {}'s pane shows no game; it says {text:?}",
                            i + 1
                        ),
                    ));
                }
            }
            *held = labels;
        }
        self.notes.extend(new_notes);
        // SAFETY: `self.hwnd` is a live compositor window handle; null rect invalidates the full client area.
        unsafe {
            windows_sys::Win32::Graphics::Gdi::InvalidateRect(self.hwnd, std::ptr::null(), 1)
        };
        self.sync_transparency();
    }
}
