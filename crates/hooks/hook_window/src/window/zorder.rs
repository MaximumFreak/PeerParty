use super::*;

thread_local! {
    /// Reentrancy guard shared by `sink_behind_compositor` and `show_behind_compositor`.
    static IN_SINK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) fn live_compositor_hwnd() -> isize {
    let comp = crate::input::compositor_hwnd() as usize as isize;
    if comp != 0 {
        // SAFETY: IsWindow safely validates whether comp refers to a live window.
        let live = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindow(comp as HWND) };
        if live != 0 {
            return comp;
        }
    }
    0
}

/// Places `h` strictly behind the fullscreen compositor window synchronously (bypassing
/// our `SetWindowPos` detour) whenever a compositor HWND is known and live.
pub(super) fn place_behind_compositor(h: isize, extra_flags: u32) -> bool {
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
    let flags =
        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE_FLAG | SWP_NOSENDCHANGING_FLAG | extra_flags;
    let ok = if let Some(swp) = SET_WINDOW_POS.get() {
        // SAFETY: Forwarding HWND and live compositor HWND to the original SetWindowPos trampoline.
        unsafe { swp.call(h, comp, 0, 0, 0, 0, flags) }
    } else {
        // SAFETY: Calling Win32 SetWindowPos with validated HWND and live compositor insert-after HWND.
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::SetWindowPos(
                h as HWND,
                comp as HWND,
                0,
                0,
                0,
                0,
                flags,
            )
        }
    };
    ok != 0
}

pub(super) fn sink_behind_compositor(h: isize) {
    let _ = place_behind_compositor(h, 0);
}

/// Atomically shows `h` directly behind the fullscreen compositor without activating or
/// promoting it to `HWND_TOP`. Returns `true` when performed, or `false` if no live
/// compositor HWND is known yet, `h == comp`, or re-entering.
pub(super) fn show_behind_compositor(h: isize) -> bool {
    place_behind_compositor(h, SWP_SHOWWINDOW_FLAG)
}

/// Whether `h` is a non-dialog, non-child top-level helper window of this process that
/// should stay behind the live fullscreen compositor during split-screen containment.
pub(super) fn is_sinkable_helper_window(h: isize) -> bool {
    if h == 0 || current_pane().is_none() || live_compositor_hwnd() == 0 {
        return false;
    }
    let hw = h as HWND;
    let mut pid = 0u32;
    // SAFETY: pid is a valid local output pointer; Win32 validates hw.
    unsafe { GetWindowThreadProcessId(hw, &mut pid) };
    // SAFETY: GetCurrentProcessId takes no arguments and always succeeds.
    if pid != unsafe { GetCurrentProcessId() } {
        return false;
    }
    // SAFETY: GetWindow validates hw and returns null on failure.
    let owner = unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::GetWindow(
            hw,
            windows_sys::Win32::UI::WindowsAndMessaging::GW_OWNER,
        )
    };
    if !owner.is_null() && is_dialog(owner) {
        return false;
    }
    // SAFETY: GetWindowLongW validates hw and reads GWL_STYLE.
    let style = unsafe { GetWindowLongW(hw, GWL_STYLE) } as u32;
    should_sink_helper_window(false, is_dialog(hw), style, true, true)
}

pub(super) const SW_MAXIMIZE_CMD: i32 = 3;
pub(super) const WM_SIZE: u32 = 0x0005;
pub(super) const SIZE_RESTORED: usize = 0;
pub(super) const MAXIMIZE_SIZE_COOLDOWN: Duration = Duration::from_millis(500);

/// Pure helper: rate-limits synthetic `WM_SIZE` notifications posted when clamping
/// `ShowWindow(SW_MAXIMIZE)` so a `WM_SIZE` handler that re-invokes `ShowWindow`
/// cannot spin in an infinite message loop.
pub(super) fn maximize_size_notify_due(last: &mut Option<Instant>, now: Instant) -> bool {
    if last.is_some_and(|at| now.saturating_duration_since(at) < MAXIMIZE_SIZE_COOLDOWN) {
        return false;
    }
    *last = Some(now);
    true
}

/// Pure helper: packs client `(width, height)` into a Win32 `WM_SIZE` `lParam`.
pub(super) fn size_lparam(w: i32, h: i32) -> isize {
    let w = w.clamp(0, u16::MAX as i32) as u32;
    let h = h.clamp(0, u16::MAX as i32) as u32;
    (w | (h << 16)) as usize as isize
}

/// Posts a synthetic `WM_SIZE` (`SIZE_RESTORED`) with the contained window's current
/// client dimensions when `ShowWindow(SW_MAXIMIZE)` is clamped to `SW_SHOWNOACTIVATE`.
/// Windows already sized to the pane at creation do not emit `WM_SIZE` on a clamped show,
/// so frameworks relying on `WM_SIZE` / `OnResize` after maximizing would miss the update.
fn notify_clamped_maximize_size(h: isize) {
    if !crate::config::screen_on("windowed") {
        return;
    }
    let _err = LastErrorGuard::new();
    // SAFETY: RECT is plain old data where all zeroes is a valid value.
    let mut r: RECT = unsafe { std::mem::zeroed() };
    // SAFETY: r is a valid local output RECT; Win32 validates h.
    if unsafe { GetClientRect(h as HWND, &mut r) } == 0 {
        return;
    }
    let w = r.right.saturating_sub(r.left);
    let ht = r.bottom.saturating_sub(r.top);
    if w <= 0 || ht <= 0 {
        return;
    }
    let due = maximize_size_notify_due(
        &mut lock_ordered(
            &PLACEMENT.maximize_size_last,
            LockLevel::Window,
            "window.maximize_size_last",
        ),
        Instant::now(),
    );
    if !due {
        return;
    }
    // SAFETY: PostMessageW validates h; WM_SIZE carries only integer width/height.
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(
            h as HWND,
            WM_SIZE,
            SIZE_RESTORED,
            size_lparam(w, ht),
        );
    }
}

/// Pure helper: resolves `(hwnd, lprc_update, hrgn_update)` for `user32!RedrawWindow`.
/// When a split-screen copy calls `RedrawWindow(NULL, ...)` (for example when exiting soft
/// fullscreen), scoping `NULL` to the copy's live primary window prevents a full-desktop
/// repaint across all panes; because `NULL` interprets `lprcUpdate`/`hrgnUpdate` in
/// desktop coordinates while a non-null `HWND` interprets them in client coordinates,
/// both are cleared when redirecting so panes away from `(0, 0)` never clip the repaint.
pub(super) fn scoped_redraw_args(
    hwnd: isize,
    in_pane: bool,
    primary: isize,
    lprc_update: *const RECT,
    hrgn_update: isize,
) -> (isize, *const RECT, isize) {
    if hwnd == 0 && in_pane && primary != 0 {
        (primary, std::ptr::null(), 0)
    } else {
        (hwnd, lprc_update, hrgn_update)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_redraw_window(
        h: isize,
        lprc_update: *const RECT,
        hrgn_update: isize,
        flags: u32,
    ) -> i32 {
        let Some(hook) = REDRAW_WINDOW.get() else {
            return 0;
        };
        let (target, lprc, hrgn) = if h == 0 && in_pane() {
            scoped_redraw_args(h, true, live_primary(), lprc_update, hrgn_update)
        } else {
            (h, lprc_update, hrgn_update)
        };
        // SAFETY: Forwarding validated/scoped arguments to the detoured RedrawWindow.
        unsafe { hook.call(target, lprc, hrgn, flags) }
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_show_window(h: isize, cmd: i32) -> i32 {
        let Some(hook) = SHOW_WINDOW.get() else { return 0 };
        let orig_cmd = cmd;
        let leaving = show_leaves_front(cmd);
        if !leaving {
            maybe_promote_contained(h);
        }
        let is_contained = contained(h).is_some();
        let cmd = if is_contained {
            let kept = kept_show(cmd);
            if kept != cmd && STATE.told_show_clamped.fetch_add(1, Ordering::Relaxed) < 3 {
                log!(
                    "window: the game's ShowWindow({cmd}) on its window is shown without minimizing, maximizing or taking the foreground ({kept})"
                );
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
        } else if (is_contained
            && matches!(
                cmd,
                SW_SHOWNOACTIVATE | windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNA
            ))
            || (sink_helper
                && matches!(
                    cmd,
                    windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL
                        | SW_MAXIMIZE_CMD
                        | SW_SHOWNOACTIVATE
                        | windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOW
                        | windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNA
                        | windows_sys::Win32::UI::WindowsAndMessaging::SW_RESTORE
                        | windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWDEFAULT
                ))
        {
            // Atomically show behind the compositor when not minimized so `ShowWindow` never
            // promotes a newly shown window to `HWND_TOP` above the fullscreen compositor.
            // SAFETY: IsIconic safely validates h.
            if unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsIconic(h as HWND) } == 0 {
                // SAFETY: IsWindowVisible safely validates h.
                let was_visible = unsafe { IsWindowVisible(h as HWND) } != 0;
                if IN_SINK.with(|f| f.get()) {
                    return i32::from(was_visible);
                }
                if show_behind_compositor(h) {
                    if is_contained && orig_cmd == SW_MAXIMIZE_CMD {
                        notify_clamped_maximize_size(h);
                    }
                    return i32::from(was_visible);
                }
            }
            sink_behind_compositor(h);
        }
        // SAFETY: Forwarding HWND and clamped show command to the detoured ShowWindow.
        let rc = unsafe { hook.call(h, cmd) };
        if (is_contained || sink_helper) && !show_leaves_front(cmd) {
            sink_behind_compositor(h);
        }
        if is_contained && orig_cmd == SW_MAXIMIZE_CMD {
            notify_clamped_maximize_size(h);
        }
        rc
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_destroy_window(h: isize) -> i32 {
        let Some(hook) = DESTROY_WINDOW.get() else { return 0 };
        VIRTUAL_CAPTURE.with(|c| if c.get() == h { c.set(0); });
        hand_foreground_on_leaving(h, true);
        // SAFETY: Forwarding original HWND to the detoured DestroyWindow.
        let rc = unsafe { hook.call(h) };
        if rc != 0 {
            forget_window(h as usize);
        }
        rc
    }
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
pub(super) fn hand_foreground_on_leaving(h: isize, destroying: bool) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{IsWindow, SetForegroundWindow};
    if h == 0 || current_pane().is_none() {
        return;
    }
    let real = match GET_FOREGROUND.get() {
        // SAFETY: Calling the detoured GetForegroundWindow trampoline with no arguments.
        Some(f) => unsafe { f.call() },
        // SAFETY: Calling Win32 GetForegroundWindow with no arguments.
        None => unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() as isize
        },
    };
    if real != h {
        return;
    }
    if destroying {
        // SAFETY: GetWindowThreadProcessId validates h; GetCurrentThreadId takes no args.
        let win_tid = unsafe { GetWindowThreadProcessId(h as HWND, std::ptr::null_mut()) };
        // SAFETY: GetCurrentThreadId takes no arguments and always succeeds.
        let cur_tid = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
        if win_tid != cur_tid {
            return;
        }
    }
    let comp = crate::input::compositor_hwnd() as usize as isize;
    if comp == 0 || comp == h {
        return;
    }
    // SAFETY: IsWindow safely validates whether comp refers to a live window.
    if unsafe { IsWindow(comp as HWND) } == 0 {
        return;
    }
    // The session's window is the launcher's, another program's.
    let mut pid = 0u32;
    // SAFETY: pid is a valid local output pointer; comp was verified live by IsWindow.
    unsafe { GetWindowThreadProcessId(comp as HWND, &mut pid) };
    // SAFETY: GetCurrentProcessId takes no arguments and always succeeds.
    if pid == 0 || pid == unsafe { GetCurrentProcessId() } {
        return;
    }
    let ok = match SET_FOREGROUND.get() {
        // SAFETY: Forwarding live compositor HWND to the detoured SetForegroundWindow trampoline.
        Some(f) => unsafe { f.call(comp) != 0 },
        // SAFETY: Calling Win32 SetForegroundWindow with the live compositor HWND.
        None => unsafe { SetForegroundWindow(comp as HWND) != 0 },
    };
    if STATE.told_foreground_taken.fetch_add(1, Ordering::Relaxed) < 5 {
        log!(
            "window: the game takes its window 0x{h:x} away while it's in front ({}): {}",
            if destroying {
                "closed"
            } else {
                "hidden or minimized"
            },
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
pub fn pane_place(
    p: PaneRect,
    screen: (u32, u32),
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) -> Option<(i32, i32)> {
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
pub fn dialog_pane_place(
    p: PaneRect,
    screen: (u32, u32),
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) -> Option<(i32, i32)> {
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
pub(super) enum OtherWindow {
    Top,
    Dialog,
}

/// Window `h` is one of this copy's own top-level windows that isn't kept in the pane:
/// either an unowned top-level window (such as a custom splash screen) or a `#32770`
/// dialog box (which includes dialog-based splash screens and startup prompts).
pub(super) fn other_top_window(h: isize) -> Option<OtherWindow> {
    if h == 0 || h as usize == STATE.primary_hwnd.load(Ordering::Relaxed) {
        return None;
    }
    let hw = h as HWND;
    let mut pid = 0u32;
    // SAFETY: pid is a valid local output pointer; Win32 validates hw.
    unsafe { GetWindowThreadProcessId(hw, &mut pid) };
    // SAFETY: GetCurrentProcessId takes no arguments and always succeeds.
    if pid != unsafe { GetCurrentProcessId() } {
        return None;
    }
    // SAFETY: GetWindowLongW validates hw and reads GWL_STYLE.
    let style = unsafe { GetWindowLongW(hw, GWL_STYLE) } as u32;
    if style & WS_CHILD != 0 {
        return None;
    }
    if is_dialog(hw) {
        return Some(OtherWindow::Dialog);
    }
    // SAFETY: GetWindow validates hw and returns null if unowned or invalid.
    unsafe { GetWindow(hw, GW_OWNER) }
        .is_null()
        .then_some(OtherWindow::Top)
}

/// Where the game's other window `h` (`other_top_window`) goes when it's placed at
/// `(x, y)` (`pane_place` or `dialog_pane_place`); `size_kept`: its size is its own
/// (`SWP_NOSIZE`). Returns `(new_x, new_y, is_dialog)`.
pub(super) fn other_window_place(
    h: isize,
    x: i32,
    y: i32,
    w: i32,
    ht: i32,
    size_kept: bool,
) -> Option<(i32, i32, bool)> {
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
        // SAFETY: RECT is plain old data where all zeroes is a valid value.
        let mut r: RECT = unsafe { std::mem::zeroed() };
        // SAFETY: r is a valid local output RECT; Win32 validates h.
        if unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect(h as HWND, &mut r) }
            == 0
        {
            return None;
        }
        (
            r.right.saturating_sub(r.left),
            r.bottom.saturating_sub(r.top),
        )
    } else {
        (w, ht)
    };
    let to = match kind {
        OtherWindow::Top => pane_place(p, screen, x, y, w, ht)?,
        OtherWindow::Dialog => dialog_pane_place(p, screen, x, y, w, ht)?,
    };
    Some((to.0, to.1, kind == OtherWindow::Dialog))
}

pub(super) type WindowMove = ((i32, i32), (i32, i32), bool);

/// Checks window `h`'s current screen rectangle against `other_window_place`. Returns
/// `(from, to, is_dialog)` when it should move over its own pane.
pub(super) fn current_other_window_place(h: isize) -> Option<WindowMove> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsIconic};
    if h == 0 {
        return None;
    }
    // SAFETY: IsIconic safely validates h.
    if unsafe { IsIconic(h as HWND) } != 0 {
        return None;
    }
    // SAFETY: RECT is plain old data where all zeroes is a valid value.
    let mut r: RECT = unsafe { std::mem::zeroed() };
    // SAFETY: r is a valid local output RECT; Win32 validates h.
    if unsafe { GetWindowRect(h as HWND, &mut r) } == 0 {
        return None;
    }
    let (w, ht) = (
        r.right.saturating_sub(r.left),
        r.bottom.saturating_sub(r.top),
    );
    let (nx, ny, is_dlg) = other_window_place(h, r.left, r.top, w, ht, false)?;
    Some(((r.left, r.top), (nx, ny), is_dlg))
}

/// Synchronously moves an already-created non-pane window (such as a `#32770` splash
/// dialog created via `CreateDialogParam*` or shown via `ShowWindow`) onto its own pane
/// on the game's own thread, so it appears over its pane immediately even if the thread
/// then blocks loading without pumping messages.
pub(super) fn place_other_window_now(h: isize) {
    let Some((from, to, is_dlg)) = current_other_window_place(h) else {
        return;
    };
    let flags = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
    match SET_WINDOW_POS.get() {
        // SAFETY: Forwarding HWND and computed pane position to the detoured SetWindowPos trampoline.
        Some(f) => unsafe { f.call(h, 0, to.0, to.1, 0, 0, flags) },
        // SAFETY: Calling Win32 SetWindowPos with validated HWND and computed pane position.
        None => unsafe { SetWindowPos(h as HWND, std::ptr::null_mut(), to.0, to.1, 0, 0, flags) },
    };
    told_other_placed(h, from, to, is_dlg);
}

macro_rules! dialog_detour {
    ($fn_name:ident, $cell:ident, $tpl_ty:ty) => {
        crate::sys::ffi::ffi_fn! {
            pub(super) unsafe extern "system" fn $fn_name(
                instance: isize,
                template: $tpl_ty,
                parent: isize,
                dlg_proc: isize,
                init_param: isize,
            ) -> isize {
                let Some(hook) = $cell.get() else { return 0 };
                // SAFETY: Forwarding original dialog-creation arguments to the detoured trampoline.
                let hwnd = unsafe { hook.call(instance, template, parent, dlg_proc, init_param) };
                if hwnd != 0 {
                    place_other_window_now(hwnd);
                }
                hwnd
            }
        }
    };
}

dialog_detour!(
    detour_create_dialog_param_w,
    CREATE_DIALOG_PARAM_W,
    *const u16
);
dialog_detour!(
    detour_create_dialog_param_a,
    CREATE_DIALOG_PARAM_A,
    *const u8
);
dialog_detour!(
    detour_create_dialog_indirect_param_w,
    CREATE_DIALOG_INDIRECT_PARAM_W,
    *const u8
);
dialog_detour!(
    detour_create_dialog_indirect_param_a,
    CREATE_DIALOG_INDIRECT_PARAM_A,
    *const u8
);

/// A top-level window the game makes that isn't put in the pane (a splash screen, which
/// is a tool window or dialog): placed by the screen it's told of, it's put over its own
/// pane (`pane_place` / `dialog_pane_place`).
pub(super) fn place_other_created(
    style: u32,
    is_dlg: bool,
    x: &mut i32,
    y: &mut i32,
    w: i32,
    h: i32,
    parent: isize,
) {
    const CW_USEDEFAULT: i32 = i32::MIN;
    if (!is_dlg && parent != 0)
        || style & WS_CHILD != 0
        || *x == CW_USEDEFAULT
        || *y == CW_USEDEFAULT
    {
        return;
    }
    let Some(p) = current_pane() else { return };
    if !is_dlg && p.x == 0 && p.y == 0 {
        return;
    }
    let Some(screen) = (if is_dlg {
        Some(screen_for_caller().unwrap_or((p.width, p.height)))
    } else {
        screen_for_caller()
    }) else {
        return;
    };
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
pub(super) fn told_other_placed(h: isize, from: (i32, i32), to: (i32, i32), is_dlg: bool) {
    if is_dlg {
        if STATE.told_dialog_placed.fetch_add(1, Ordering::Relaxed) < 5 {
            log!(
                "window: the game placed its dialog/splash 0x{h:x} at ({}, {}): put at ({}, {}), over its own pane",
                from.0,
                from.1,
                to.0,
                to.1
            );
        }
        return;
    }
    if STATE.told_other_placed.fetch_add(1, Ordering::Relaxed) < 5 {
        log!(
            "window: the game placed its other window 0x{h:x} (not the one in the pane, such as a splash screen) at ({}, {}) on the screen it's told of: put at ({}, {}), over its own pane",
            from.0,
            from.1,
            to.0,
            to.1
        );
    }
}
