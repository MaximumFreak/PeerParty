use super::*;

mod create;

pub use create::should_sink_helper_window;
#[cfg(test)]
pub(super) use create::{
    DIALOG_CLASS_ATOM, WDA_EXCLUDEFROMCAPTURE, WDA_MONITOR, is_dialog_class_a, is_dialog_class_w,
};
pub(super) use create::{
    detour_create_window_ex_a, detour_create_window_ex_w, detour_set_window_display_affinity,
    detour_set_window_placement,
};
#[cfg(test)]
pub use create::{
    kept_window_placement, should_contain_created_window, should_defer_create_visible,
    should_noop_display_affinity, workspace_origin_offset,
};

pub(super) fn current_pane() -> Option<PaneRect> {
    if !STATE.viewport_active.load(Ordering::Relaxed) {
        return None;
    }
    let guard = lock_ordered(&STATE.spec, LockLevel::Window, "window.spec");
    guard
        .as_ref()
        .and_then(|s| s.pane)
        .filter(|p| p.width > 0 && p.height > 0)
}

/// Finds this process's biggest visible unowned top-level window when `PRIMARY_HWND`
/// hasn't been reported by graphics hooks yet.
/// A standard dialog box (Windows' dialog class: a message box, a start-up prompt): the
/// session puts it over the pane at its own size; it's never the game's window.
pub(super) const DIALOG_CLASS: [u16; 6] = [
    b'#' as u16,
    b'3' as u16,
    b'2' as u16,
    b'7' as u16,
    b'7' as u16,
    b'0' as u16,
];

pub(super) fn is_dialog(h: HWND) -> bool {
    let mut class = [0u16; 16];
    // SAFETY: `class` is a valid writable UTF-16 buffer of length `class.len()`.
    let n = unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::GetClassNameW(
            h,
            class.as_mut_ptr(),
            class.len() as i32,
        )
    }
    .max(0) as usize;
    class.get(..n).unwrap_or(&class) == DIALOG_CLASS
}

pub(super) fn find_own_window() -> usize {
    struct Find {
        pid: u32,
        best: HWND,
        area: i64,
    }
    crate::sys::ffi::ffi_fn! {
        unsafe extern "system" fn each(h: HWND, l: isize) -> i32 {
            // SAFETY: `l` is `&mut Find` passed by `find_own_window` for the duration of `EnumWindows`.
            let f = unsafe { &mut *(l as *mut Find) };
            let mut pid = 0u32;
            // SAFETY: `pid` is a valid writable `u32` and `GetWindowThreadProcessId` validates `h`.
            unsafe { GetWindowThreadProcessId(h, &mut pid) };
            // SAFETY: `IsWindowVisible` and `GetWindow` accept any `HWND` handle safely.
            if pid != f.pid || unsafe { IsWindowVisible(h) } == 0 || !unsafe { GetWindow(h, GW_OWNER) }.is_null() || is_dialog(h) {
                return 1;
            }
            // SAFETY: `RECT` is all-integer POD so zero-initialization is valid.
            let mut r: RECT = unsafe { std::mem::zeroed() };
            // SAFETY: `r` is a valid writable `RECT`.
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
    }
    let mut f = Find {
        pid: current_pid(),
        best: std::ptr::null_mut(),
        area: 0,
    };
    // SAFETY: `each` receives a pointer to `f`, which remains valid until `EnumWindows` returns.
    unsafe { EnumWindows(Some(each), &mut f as *mut Find as isize) };
    f.best as usize
}

/// Consolidated runtime state for pane repositioning and `WM_MOVE` rate limiting.
///
/// Lock discipline: `pending_pane` and `move_tell` are independent leaf mutexes; never
/// hold either across `SetWindowPos` or `PostMessageW`.
pub(super) struct PlacementState {
    /// The pane the game's window is to be put in next (`reposition_window`), and whether
    /// a live pane resize should also bracket `SetWindowPos` with `WM_ENTERSIZEMOVE`/`WM_EXITSIZEMOVE`.
    pub(super) pending_pane: traced::Mutex<Option<(PaneRect, bool)>>,
    pub(super) repositioning: AtomicBool,
    pub(super) move_tell: traced::Mutex<MoveTell>,
    pub(super) has_move_owed: AtomicBool,
    pub(super) maximize_size_last: traced::Mutex<Option<Instant>>,
    told_move: AtomicUsize,
    told_kept: AtomicUsize,
}

impl PlacementState {
    const fn new() -> Self {
        Self {
            pending_pane: traced::Mutex::new("window.pending_pane", None),
            repositioning: AtomicBool::new(false),
            move_tell: traced::Mutex::new(
                "window.move_tell",
                MoveTell {
                    owed: None,
                    since: None,
                    told: 0,
                },
            ),
            has_move_owed: AtomicBool::new(false),
            maximize_size_last: traced::Mutex::new("window.maximize_size_last", None),
            told_move: AtomicUsize::new(0),
            told_kept: AtomicUsize::new(0),
        }
    }
}

pub(super) static PLACEMENT: PlacementState = PlacementState::new();

/// Puts the game's window in `pane`, on a thread of its own: the calls wait on the
/// game's window thread, and the one asking (the session's connection) mustn't wait on
/// a game busy loading or holding a lock its window thread wants. Panes asked for while
/// one is being done: the last one is done next.
pub(super) fn reposition_window(pane: PaneRect) {
    reposition_window_with(pane, false);
}

pub(super) fn reposition_window_with(pane: PaneRect, notify_resize: bool) {
    if pane.width == 0 || pane.height == 0 {
        return;
    }
    {
        let mut g = lock_ordered(
            &PLACEMENT.pending_pane,
            LockLevel::Window,
            "window.pending_pane",
        );
        let keep_notify = g.is_some_and(|(_, n)| n);
        *g = Some((pane, notify_resize || keep_notify));
    }
    if PLACEMENT.repositioning.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("peerparty-pane".into())
        .spawn(|| {
            loop {
                loop {
                    let Some((p, notify)) = lock_ordered(
                        &PLACEMENT.pending_pane,
                        LockLevel::Window,
                        "window.pending_pane",
                    )
                    .take() else {
                        break;
                    };
                    put_in_pane(p, notify);
                }
                PLACEMENT.repositioning.store(false, Ordering::Release);
                // One asked for between the last look and the flag going down.
                if lock_ordered(
                    &PLACEMENT.pending_pane,
                    LockLevel::Window,
                    "window.pending_pane",
                )
                .is_none()
                    || PLACEMENT.repositioning.swap(true, Ordering::AcqRel)
                {
                    break;
                }
            }
        });
    if spawned.is_err() {
        PLACEMENT.repositioning.store(false, Ordering::Release);
        let pending = lock_ordered(
            &PLACEMENT.pending_pane,
            LockLevel::Window,
            "window.pending_pane",
        )
        .take();
        if let Some((p, notify)) = pending {
            put_in_pane(p, notify);
        }
    }
}

/// Restores a contained split-screen game window to the taskbar if the session's
/// compositor process goes away while the game is still running (otherwise the game
/// stays trapped as a `WS_EX_TOOLWINDOW` with no taskbar button or Alt+Tab entry).
pub fn restore_from_compositor() {
    if !STATE.viewport_active.swap(false, Ordering::AcqRel) {
        return;
    }
    STATE.focus_spoof.store(false, Ordering::Release);
    let mut hwnd = live_primary() as usize;
    if hwnd == 0 {
        hwnd = find_own_window();
    }
    if hwnd == 0 {
        return;
    }
    let h = hwnd as HWND;
    // SAFETY: `h` is a live top-level window handle and Win32 validates asynchronous style/pos updates.
    unsafe {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SWP_ASYNCWINDOWPOS, SWP_NOMOVE, SWP_NOSIZE, ShowWindowAsync,
        };
        let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
        let want_ex = (ex & !(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE)) | WS_EX_APPWINDOW;
        let toggle = IsWindowVisible(h) != 0
            && ((ex & WS_EX_TOOLWINDOW) != 0 || (ex & WS_EX_APPWINDOW) == 0);
        if toggle {
            ShowWindowAsync(h, SW_HIDE);
        }
        if want_ex != ex {
            SetWindowLongW(h, GWL_EXSTYLE, want_ex as i32);
        }
        SetWindowPos(
            h,
            std::ptr::null_mut(),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED | SWP_ASYNCWINDOWPOS,
        );
        if toggle {
            ShowWindowAsync(h, SW_SHOWNOACTIVATE);
        }
    }
    log!(
        "window: the session's window went away: restored taskbar visibility for game window 0x{hwnd:x}"
    );
}

/// Re-applies the game window's pane placement and size asynchronously on the pane thread
/// (for example when an exclusive-fullscreen swap chain adopts a non-pane backbuffer size
/// or returns to the pane's size).
pub fn sync_window_size() {
    if let Some(pane) = current_pane() {
        reposition_window(pane);
    }
}

/// A size as Win32 takes it: past i32's range, its largest.
pub(super) fn clamp_i32(v: u32) -> i32 {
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

pub(super) fn put_in_pane(pane: PaneRect, notify_resize: bool) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        HWND_NOTOPMOST, PostMessageW, SWP_ASYNCWINDOWPOS, SWP_NOMOVE, SWP_NOSENDCHANGING,
        SWP_NOSIZE, SendNotifyMessageW, ShowWindowAsync, WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE,
        WS_EX_TOPMOST,
    };
    let mut hwnd = live_primary() as usize;
    if hwnd == 0 {
        hwnd = find_own_window();
        if hwnd != 0 {
            // Made too small to be contained (a window sized to its resolution after it's
            // made): not seen being made, so taken up as the game's window here, focus
            // wrapper included, or it's told of every focus loss and never asked for its
            // cursor (WM_SETCURSOR), and the session's pointer shows over its own.
            log!(
                "window: the game's window 0x{hwnd:x} was found in the process's windows (it wasn't contained as it was made): it's the game's window now"
            );
            set_primary_window(hwnd, false);
        }
    }
    if hwnd == 0 {
        return;
    }
    let h = hwnd as HWND;
    let (tw, th) = target_window_size(pane, crate::video::fullscreen::frame_window_size());
    // SAFETY: `h` is a live game window handle and all Win32 messages/flags carry scalar payloads.
    unsafe {
        let mut cur: RECT = std::mem::zeroed();
        let (cur_w, cur_h) = if GetClientRect(h, &mut cur) != 0 {
            (
                cur.right.saturating_sub(cur.left),
                cur.bottom.saturating_sub(cur.top),
            )
        } else {
            (0, 0)
        };
        let send_sizemove = notify_resize && cur_w > 0 && cur_h > 0 && (cur_w != tw || cur_h != th);
        let style = GetWindowLongW(h, GWL_STYLE) as u32;
        let want_style = (style & !CHROME_STYLES) | WS_POPUP;
        let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
        let wine = crate::sys::wine::is_wine();
        let want_ex = contained_ex_style(ex, wine);
        let toggle = IsWindowVisible(h) != 0
            && ((ex & WS_EX_TOOLWINDOW) == 0 || ((ex & WS_EX_APPWINDOW) != 0) != wine);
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
            SetWindowPos(
                h,
                HWND_NOTOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
            );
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
            SWP_NOZORDER
                | SWP_NOACTIVATE
                | SWP_FRAMECHANGED
                | SWP_ASYNCWINDOWPOS
                | SWP_NOSENDCHANGING,
        );
        if send_sizemove {
            PostMessageW(h, WM_EXITSIZEMOVE, 0, 0);
            log!(
                "window: resized game window 0x{hwnd:x} from {cur_w}x{cur_h} to {tw}x{th} (with WM_ENTERSIZEMOVE/WM_EXITSIZEMOVE)"
            );
        }
    }
}

/// The pane the game's own window is kept in, when `h` is that window.
pub(super) fn contained(h: isize) -> Option<PaneRect> {
    if h == 0 || h as usize != STATE.primary_hwnd.load(Ordering::Relaxed) {
        return None;
    }
    current_pane()
}

/// The `WM_MOVE`s `tell_true_place` posts: one not yet handled (`owed`, when posted)
/// and how many in the second since `since`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct MoveTell {
    pub(super) owed: Option<Instant>,
    pub(super) since: Option<Instant>,
    pub(super) told: u32,
}

/// A posted `WM_MOVE` not handled in this long (a window procedure PeerParty doesn't
/// wrap) no longer holds the next one back.
pub(super) const MOVE_OWED_FOR: Duration = Duration::from_millis(500);
/// At most this many a second: a game that answers `WM_MOVE` by moving its window again
/// would otherwise go round for good.
pub(super) const MOVE_TELLS_PER_SECOND: u32 = 8;

/// Pure helper: whether another `WM_MOVE` is posted at `now` (and notes it). Several
/// moves before the first is handled share it; it says where the window is when handled.
pub(super) fn move_tell_due(t: &mut MoveTell, now: Instant) -> bool {
    if t.owed
        .is_some_and(|at| now.saturating_duration_since(at) < MOVE_OWED_FOR)
    {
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
pub(super) fn move_lparam((x, y): (i32, i32)) -> isize {
    ((x as u16 as u32) | ((y as u16 as u32) << 16)) as i32 as isize
}

/// Where window `h`'s client area starts on the screen.
pub(super) fn client_origin(h: isize) -> Option<(i32, i32)> {
    let mut pt = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
    // SAFETY: `pt` is a valid initialized `POINT` and `ClientToScreen` validates `h`.
    (unsafe { windows_sys::Win32::Graphics::Gdi::ClientToScreen(h as HWND, &mut pt) } != 0)
        .then_some((pt.x, pt.y))
}

/// The game moved its window to `asked` and it was kept in its pane instead: if it was
/// already there Windows says nothing, and an engine that keeps the place it asked for
/// as its window's (from its own call, not Windows' answer) places the cursor, its
/// clicks and its `ClipCursor` rect by a window somewhere else, so the mouse misses
/// everything (a pane not at the screen's top left; one there happens to match). A
/// posted `WM_MOVE` says where the window is, after the game's call has returned, just
/// as Windows would have had the window moved. It only says what is true, so a game
/// that already knows changes nothing.
pub(super) fn tell_true_place(h: isize, asked: (i32, i32)) {
    if !crate::config::screen_on("windowed") {
        return;
    }
    let due = {
        let mut t = lock_ordered(&PLACEMENT.move_tell, LockLevel::Window, "window.move_tell");
        let due = move_tell_due(&mut t, Instant::now());
        if due {
            PLACEMENT.has_move_owed.store(true, Ordering::Release);
        }
        due
    };
    if !due {
        return;
    }
    let Some(o) = client_origin(h) else { return };
    // SAFETY: `PostMessageW` validates `h` and `WM_MOVE` carries a packed coordinate scalar.
    let ok = unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(
            h as HWND,
            WM_MOVE,
            0,
            move_lparam(o),
        )
    } != 0;
    if ok && PLACEMENT.told_move.fetch_add(1, Ordering::Relaxed) < 3 {
        log!(
            "window: the game asked for its window at ({}, {}); kept in its pane, it's told it's at ({}, {}) (WM_MOVE), so its mouse and cursor clip are worked out from where it is",
            asked.0,
            asked.1,
            o.0,
            o.1
        );
    }
}

/// Says once in the log that the game tried to move its window out of its pane.
pub(super) fn told_kept(what: &str) {
    if PLACEMENT.told_kept.fetch_add(1, Ordering::Relaxed) < 3 {
        log!("window: the game's {what} would take its window out of its pane: kept there");
    }
}

pub(super) const SWP_NOSIZE: u32 = 0x0001;
pub(super) const SWP_NOMOVE: u32 = 0x0002;
pub(super) const SWP_NOZORDER_FLAG: u32 = 0x0004;
pub(super) const SWP_NOACTIVATE_FLAG: u32 = 0x0010;
pub(super) const SWP_SHOWWINDOW_FLAG: u32 = 0x0040;
pub(super) const SWP_HIDEWINDOW_FLAG: u32 = 0x0080;
pub(super) const SWP_NOSENDCHANGING_FLAG: u32 = 0x0400;

/// Pure helper: a `SetWindowPos` on the game's window in pane `p`: its place and size
/// are the pane's, and it isn't put in front of anything (it stays behind the session's
/// window). Returns the call's x, y, width, height and flags.
pub fn kept_window_pos(
    p: PaneRect,
    x: i32,
    y: i32,
    cx: i32,
    cy: i32,
    flags: u32,
) -> (i32, i32, i32, i32, u32) {
    let (x, y) = if flags & SWP_NOMOVE == 0 {
        (p.x, p.y)
    } else {
        (x, y)
    };
    let (cx, cy) = if flags & SWP_NOSIZE == 0 {
        (clamp_i32(p.width), clamp_i32(p.height))
    } else {
        (cx, cy)
    };
    (x, y, cx, cy, flags | SWP_NOZORDER_FLAG)
}

/// Pure helper: resolves `(hwnd_insert_after, flags)` for a contained window's
/// `SetWindowPos`. When `SWP_SHOWWINDOW` is set and a live compositor HWND exists
/// (different from `h`), places `h` directly behind `comp` atomically instead of
/// keeping `SWP_NOZORDER` (which leaves a newly created hidden window at `HWND_TOP`).
pub fn kept_window_pos_zorder(h: isize, nflags: u32, comp: isize) -> (isize, u32) {
    if (nflags & SWP_SHOWWINDOW_FLAG) != 0 && comp != 0 && comp != h {
        (
            comp,
            (nflags & !SWP_NOZORDER_FLAG) | SWP_NOACTIVATE_FLAG | SWP_NOSENDCHANGING_FLAG,
        )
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
    let raising = (flags & SWP_HIDEWINDOW_FLAG) == 0
        && (flags & SWP_NOZORDER_FLAG) == 0
        && after != HWND_NOTOPMOST
        && after != HWND_BOTTOM;
    if (showing || raising) && comp != 0 && comp != h {
        (
            comp,
            (flags & !SWP_NOZORDER_FLAG) | SWP_NOACTIVATE_FLAG | SWP_NOSENDCHANGING_FLAG,
        )
    } else {
        (after, flags)
    }
}

/// Pure helper: extended style for a contained split-screen game window.
///
/// On Windows, strips `WS_EX_APPWINDOW` and `WS_EX_TOPMOST` and sets `WS_EX_TOOLWINDOW |
/// WS_EX_NOACTIVATE` so the game stays out of the taskbar/Alt-Tab and behind the
/// compositor. Under Wine/Proton (`winex11.drv`), a borderless `WS_POPUP` shown with
/// `SW_SHOWNOACTIVATE` and no `WS_EX_APPWINDOW` fails `is_window_managed()` and becomes
/// an X11 `override_redirect` window, which Gamescope composites on its `overrideWindow`
/// layer strictly above `focusWindow` (PeerParty's compositor and ShellUi). Keeping
/// `WS_EX_APPWINDOW` alongside `WS_EX_NOACTIVATE` makes `winex11.drv` create a managed
/// X11 window (`override_redirect = False`) while still setting
/// `_NET_WM_STATE_SKIP_TASKBAR | _NET_WM_STATE_SKIP_PAGER`.
pub fn contained_ex_style(ex: u32, wine: bool) -> u32 {
    if wine {
        (ex | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_APPWINDOW) & !WS_EX_TOPMOST
    } else {
        (ex | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE) & !(WS_EX_APPWINDOW | WS_EX_TOPMOST)
    }
}

/// Pure helper: a style the game sets on its window in a pane: no frame, no topmost,
/// no taskbar button (and kept WM-managed under Wine/Proton).
pub fn kept_style_for(index: i32, v: u32, wine: bool) -> u32 {
    match index {
        GWL_STYLE => (v & !CHROME_STYLES) | WS_POPUP,
        GWL_EXSTYLE => contained_ex_style(v, wine),
        _ => v,
    }
}

/// Pure helper: a style the game sets on its window in a pane: no frame, no topmost,
/// no taskbar button.
pub fn kept_style(index: i32, v: u32) -> u32 {
    kept_style_for(index, v, crate::sys::wine::is_wine())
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

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_set_window_pos(h: isize, after: isize, x: i32, y: i32, cx: i32, cy: i32, flags: u32) -> i32 {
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
                    // SAFETY: Forwards adjusted window placement to original `SetWindowPos`.
                    return unsafe { hook.call(h, nafter, nx, ny, cx, cy, nflags) };
                }
            } else if nflags & SWP_SHOWWINDOW_FLAG != 0
                && let Some((from, to, is_dlg)) = current_other_window_place(h)
            {
                told_other_placed(h, from, to, is_dlg);
                // SAFETY: Forwards adjusted window placement to original `SetWindowPos`.
                return unsafe { hook.call(h, nafter, to.0, to.1, cx, cy, nflags & !SWP_NOMOVE) };
            }
            // SAFETY: Forwards caller arguments to original `SetWindowPos`.
            return unsafe { hook.call(h, nafter, x, y, cx, cy, nflags) };
        };
        let (tw, th) = target_window_size(p, crate::video::fullscreen::frame_window_size());
        (p.width, p.height) = (tw as u32, th as u32);
        let (nx, ny, ncx, ncy, nflags) = kept_window_pos(p, x, y, cx, cy, flags);
        // HWND_NOTOPMOST only takes it down: that one goes through (unless also showing).
        const HWND_NOTOPMOST: isize = -2;
        if after == HWND_NOTOPMOST && (flags & SWP_SHOWWINDOW_FLAG) == 0 {
            // SAFETY: Forwards adjusted pane coordinates to original `SetWindowPos`.
            let rc = unsafe { hook.call(h, after, nx, ny, ncx, ncy, flags) };
            if rc != 0 && flags & SWP_NOMOVE == 0 && (nx, ny) != (x, y) {
                tell_true_place(h, (x, y));
            }
            return rc;
        }
        if (nx, ny, ncx, ncy) != (x, y, cx, cy) || (flags & SWP_NOZORDER_FLAG == 0 && after != 0) {
            told_kept("SetWindowPos");
        }
        let (nafter, nflags) = kept_window_pos_zorder(h, nflags, live_compositor_hwnd());
        // SAFETY: Forwards adjusted pane placement and z-order to original `SetWindowPos`.
        let rc = unsafe { hook.call(h, nafter, nx, ny, ncx, ncy, nflags) };
        if rc != 0 && flags & SWP_NOMOVE == 0 && (nx, ny) != (x, y) {
            tell_true_place(h, (x, y));
        }
        rc
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_move_window(h: isize, x: i32, y: i32, w: i32, ht: i32, repaint: i32) -> i32 {
        let Some(hook) = MOVE_WINDOW.get() else { return 0 };
        maybe_promote_contained(h);
        match contained(h) {
            Some(p) => {
                let (tw, th) = target_window_size(p, crate::video::fullscreen::frame_window_size());
                if (x, y, w, ht) != (p.x, p.y, tw, th) {
                    told_kept("MoveWindow");
                }
                // SAFETY: Forwards pane placement to original `MoveWindow`.
                let rc = unsafe { hook.call(h, p.x, p.y, tw, th, repaint) };
                if rc != 0 && (x, y) != (p.x, p.y) {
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
                // SAFETY: Forwards adjusted coordinates to original `MoveWindow`.
                unsafe { hook.call(h, nx, ny, w, ht, repaint) }
            }
        }
    }
}

fn set_window_long_impl(
    cell: &DetourSlot<SetWindowLongFn>,
    wide: bool,
    h: isize,
    index: i32,
    v: i32,
) -> i32 {
    let Some(hook) = cell.get() else { return 0 };
    // x86's SetWindowLongW/A is its SetWindowLongPtrW/A (on x64 it refuses GWL_WNDPROC).
    if cfg!(target_pointer_width = "32")
        && index == GWLP_WNDPROC
        && let Some(prev) = proc_set_by_game(h, wide, v as isize)
    {
        return prev as i32;
    }
    let v = if matches!(index, GWL_STYLE | GWL_EXSTYLE) {
        maybe_promote_contained(h);
        if contained(h).is_some() {
            kept_style(index, v as u32) as i32
        } else {
            v
        }
    } else {
        v
    };
    // SAFETY: Forwards adjusted style or window-long value to original `SetWindowLong*`.
    unsafe { hook.call(h, index, v) }
}

fn set_window_long_ptr_impl(
    cell: &DetourSlot<SetWindowLongPtrFn>,
    wide: bool,
    h: isize,
    index: i32,
    v: isize,
) -> isize {
    let Some(hook) = cell.get() else { return 0 };
    if index == GWLP_WNDPROC
        && let Some(prev) = proc_set_by_game(h, wide, v)
    {
        return prev;
    }
    let v = if matches!(index, GWL_STYLE | GWL_EXSTYLE) {
        maybe_promote_contained(h);
        if contained(h).is_some() {
            kept_style(index, v as u32) as isize
        } else {
            v
        }
    } else {
        v
    };
    // SAFETY: Forwards adjusted style or pointer value to original `SetWindowLongPtr*`.
    unsafe { hook.call(h, index, v) }
}

fn get_window_long_ptr_impl(
    cell: &DetourSlot<GetWindowLongPtrFn>,
    wide: bool,
    h: isize,
    index: i32,
) -> isize {
    let Some(hook) = cell.get() else { return 0 };
    if index == GWLP_WNDPROC
        && let Some(p) = proc_seen_by_game(h, wide)
    {
        return p;
    }
    // SAFETY: Forwards caller arguments to original `GetWindowLongPtr*`.
    unsafe { hook.call(h, index) }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_set_window_long_w(h: isize, index: i32, v: i32) -> i32 {
        set_window_long_impl(&SET_LONG_W, true, h, index, v)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_set_window_long_a(h: isize, index: i32, v: i32) -> i32 {
        set_window_long_impl(&SET_LONG_A, false, h, index, v)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_set_window_long_ptr_w(h: isize, index: i32, v: isize) -> isize {
        set_window_long_ptr_impl(&SET_LONG_PTR_W, true, h, index, v)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_set_window_long_ptr_a(h: isize, index: i32, v: isize) -> isize {
        set_window_long_ptr_impl(&SET_LONG_PTR_A, false, h, index, v)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_get_window_long_ptr_w(h: isize, index: i32) -> isize {
        get_window_long_ptr_impl(&GET_LONG_PTR_W, true, h, index)
    }
}

crate::sys::ffi::ffi_fn! {
    pub(super) unsafe extern "system" fn detour_get_window_long_ptr_a(h: isize, index: i32) -> isize {
        get_window_long_ptr_impl(&GET_LONG_PTR_A, false, h, index)
    }
}
