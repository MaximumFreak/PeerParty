//! Desktop Mode and native Wayland focus tracking, peer XID registry, and `/proc`
//! session process-tree matching.

use peerparty_base::sync::Mutex;
use std::ffi::{c_int, c_uint};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use super::ffi::{
    Atom, Display, NOTIFY_GRAB, NOTIFY_POINTER, NOTIFY_UNGRAB, Window, X, X11_HELPER_LOCK,
    ensure_nonfatal_x11_errors, read_cardinal_property_raw, window_net_wm_pid,
};
use super::gamescope::demote_xwayland_game_windows;
use super::lock;

/// Active X11 compositor window IDs across monitors so `FOCUS_OUT` when switching focus
/// between two PeerParty compositor windows does not wipe held keys.
static PEER_XIDS: Mutex<Vec<Window>> = Mutex::new(Vec::new());
/// Number of active native Wayland compositor windows (so `peer_focused()` tracks Wayland
/// keyboard focus cleanly alongside X11 windows).
static WAYLAND_WINDOWS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Per-monitor bitmask of native Wayland compositor surfaces currently holding
/// `wl_keyboard` focus so switching between Monitor 0 and Monitor 1 never drops focus.
static WAYLAND_FOCUSED_MASK: AtomicU64 = AtomicU64::new(0);
/// Monotonic sequence incremented on every Wayland focus or guard-teardown transition so
/// a slow X11 roundtrip on an earlier `Leave` cannot overwrite a newer transition's result.
static WAYLAND_FOCUS_SEQ: AtomicU64 = AtomicU64::new(0);
/// Serializes `PEER_FOCUSED` updates across Wayland monitor threads so a slow X11
/// roundtrip on Monitor 0's `Leave` cannot clobber a concurrent `Enter` on Monitor 1.
static WAYLAND_FOCUS_LOCK: Mutex<()> = Mutex::new(());
/// Serializes unit tests that inspect or mutate process-global focus statics.
#[cfg(test)]
pub(super) static FOCUS_TEST_LOCK: Mutex<()> = Mutex::new(());
/// Active game instance PIDs belonging to this session so a newly mapped Proton/Wine game
/// window receiving X11 focus in Desktop Mode does not falsely mark PeerParty unfocused.
static SESSION_PIDS: Mutex<Vec<u32>> = Mutex::new(Vec::new());
/// Tracks whether any PeerParty compositor window currently holds input focus in
/// Desktop Mode (always treated as focused under Gamescope or with no open window).
pub(super) static PEER_FOCUSED: AtomicBool = AtomicBool::new(true);

pub(super) const IDLE_CURSOR_HIDE: Duration = Duration::from_millis(1500);

/// RAII guard tracking an active native Wayland compositor window.
pub struct WaylandWindowGuard(usize);

impl WaylandWindowGuard {
    /// Registers an active native Wayland compositor window for `monitor`.
    pub fn register(monitor: usize) -> Self {
        let _focus_guard = lock(&WAYLAND_FOCUS_LOCK);
        WAYLAND_WINDOWS.fetch_add(1, Ordering::AcqRel);
        WAYLAND_FOCUS_SEQ.fetch_add(1, Ordering::AcqRel);
        PEER_FOCUSED.store(true, Ordering::Release);
        Self(monitor)
    }
}

impl Drop for WaylandWindowGuard {
    fn drop(&mut self) {
        let _focus_guard = lock(&WAYLAND_FOCUS_LOCK);
        let bit = 1u64 << self.0.min(63);
        WAYLAND_FOCUSED_MASK.fetch_and(!bit, Ordering::AcqRel);
        let prev = WAYLAND_WINDOWS.fetch_sub(1, Ordering::AcqRel);
        if prev <= 1 && lock(&PEER_XIDS).is_empty() {
            WAYLAND_FOCUSED_MASK.store(0, Ordering::Release);
            WAYLAND_FOCUS_SEQ.fetch_add(1, Ordering::AcqRel);
            PEER_FOCUSED.store(true, Ordering::Release);
            lock(&SESSION_PIDS).clear();
        }
    }
}

/// Checks whether the current XWayland input focus belongs to one of PeerParty's own
/// session game windows (e.g. a newly mapped Proton/Wine XWayland window that briefly
/// pulled KWin keyboard focus away from our native Wayland compositor).
fn xwayland_focus_belongs_to_session() -> bool {
    if std::env::var_os("DISPLAY").is_none_or(|v| v.is_empty()) {
        return false;
    }
    let _guard = lock(&X11_HELPER_LOCK);
    let Some(x) = X::get() else { return false };
    let Some(get_focus) = x.get_input_focus else {
        return false;
    };
    ensure_nonfatal_x11_errors(x);
    // SAFETY: `X11_HELPER_LOCK` serializes helper connections and `null` opens default `DISPLAY`.
    let dpy = unsafe { (x.open)(std::ptr::null()) };
    if dpy.is_null() {
        return false;
    }
    let mut focus_win: Window = 0;
    let mut revert: c_int = 0;
    // SAFETY: `dpy` is non-null and both out-pointers refer to valid stack locals.
    unsafe { get_focus(dpy, &mut focus_win, &mut revert) };
    // SAFETY: `dpy` is valid and the atom name is a static NUL-terminated C string.
    let net_wm_pid = unsafe { (x.intern)(dpy, c"_NET_WM_PID".as_ptr(), 0) };
    // SAFETY: `dpy` is valid and the atom name is a static NUL-terminated C string.
    let wine_style = unsafe { (x.intern)(dpy, c"_WINE_HWND_STYLE".as_ptr(), 0) };
    let has_session = !lock(&SESSION_PIDS).is_empty();
    let belongs = focus_win > 1
        && (focus_belongs_to_peer(x, dpy, focus_win, net_wm_pid)
            || (has_session
                && window_net_wm_pid(x, dpy, focus_win, net_wm_pid).is_none()
                && read_cardinal_property_raw(x, dpy, focus_win, wine_style).is_some()));
    // SAFETY: `dpy` was opened by `(x.open)` above and is not used after closing.
    unsafe { (x.close)(dpy) };
    belongs
}

/// Returns whether any native Wayland compositor surface currently holds `wl_keyboard` focus.
pub fn wayland_any_focused() -> bool {
    WAYLAND_FOCUSED_MASK.load(Ordering::Acquire) != 0
}

/// Applies a computed Wayland focus transition under `WAYLAND_FOCUS_LOCK` only if no newer
/// focus or window-lifecycle transition has incremented `WAYLAND_FOCUS_SEQ` since `seq`.
fn commit_wayland_focus_if_current(
    seq: u64,
    xw_session: bool,
    couch: bool,
) -> Option<(u64, bool, bool)> {
    let _focus_guard = lock(&WAYLAND_FOCUS_LOCK);
    if WAYLAND_FOCUS_SEQ.load(Ordering::Acquire) != seq {
        return None;
    }
    let live_mask = WAYLAND_FOCUSED_MASK.load(Ordering::Acquire);
    let next_focused = crate::wayland::wayland_effective_focus(live_mask, xw_session, couch);
    let prev_focused = PEER_FOCUSED.swap(next_focused, Ordering::AcqRel);
    Some((live_mask, prev_focused, next_focused))
}

/// Updates Desktop Mode focus state from native Wayland `wl_keyboard::Enter` / `Leave` on
/// `monitor`. Returns the effective `peer_focused` state after the transition.
pub fn set_wayland_focus(monitor: usize, entered: bool) -> bool {
    let bit = 1u64 << monitor.min(63);
    let (prev_mask, seq) = {
        let _focus_guard = lock(&WAYLAND_FOCUS_LOCK);
        let prev_mask = if entered {
            WAYLAND_FOCUSED_MASK.fetch_or(bit, Ordering::AcqRel)
        } else {
            WAYLAND_FOCUSED_MASK.fetch_and(!bit, Ordering::AcqRel)
        };
        let next_mask = crate::wayland::wayland_focus_mask_update(prev_mask, monitor, entered);
        let seq = WAYLAND_FOCUS_SEQ.fetch_add(1, Ordering::AcqRel) + 1;
        if next_mask != 0 || WAYLAND_WINDOWS.load(Ordering::Acquire) == 0 {
            let next_focused = crate::wayland::wayland_effective_focus(next_mask, false, false);
            let prev_focused = PEER_FOCUSED.swap(next_focused, Ordering::AcqRel);
            drop(_focus_guard);
            if next_mask != prev_mask || next_focused != prev_focused {
                peerparty_rt::logging::shell_note(&format!(
                    "wayland: focus mon={monitor} entered={entered} mask={prev_mask:#x}->{next_mask:#x} xw_session=false couch=false peer_focused={prev_focused}->{next_focused}"
                ));
            }
            return next_focused;
        }
        (prev_mask, seq)
    };
    let couch = peerparty_rt::shell_state::is_couch_session();
    let xw_session = xwayland_focus_belongs_to_session();
    if xw_session && WAYLAND_FOCUS_SEQ.load(Ordering::Acquire) == seq {
        demote_xwayland_game_windows();
    }
    // Re-read the live mask and sequence under lock after the blocking X11 check so a
    // concurrent `wl_keyboard::Enter` / `Leave` or teardown cannot be overwritten by a
    // stale X11 focus probe result.
    let Some((live_mask, prev_focused, next_focused)) =
        commit_wayland_focus_if_current(seq, xw_session, couch)
    else {
        return PEER_FOCUSED.load(Ordering::Acquire);
    };
    if live_mask != prev_mask || next_focused != prev_focused {
        peerparty_rt::logging::shell_note(&format!(
            "wayland: focus mon={monitor} entered={entered} mask={prev_mask:#x}->{live_mask:#x} xw_session={xw_session} couch={couch} peer_focused={prev_focused}->{next_focused}"
        ));
    }
    next_focused
}

/// Updates the active session game PIDs recognized as in-session foreground windows.
pub fn set_session_pids(pids: &[u32]) {
    let mut list = lock(&SESSION_PIDS);
    if list.as_slice() != pids {
        list.clear();
        list.extend_from_slice(pids);
    }
}

/// Whether a PeerParty compositor window currently holds input focus in Desktop Mode.
pub fn peer_focused() -> bool {
    if peerparty_rt::linux_display::in_gamescope()
        || (lock(&PEER_XIDS).is_empty() && WAYLAND_WINDOWS.load(Ordering::Acquire) == 0)
    {
        return true;
    }
    PEER_FOCUSED.load(Ordering::Acquire)
}

/// Returns whether the native X11 cursor should be hidden based on explicit hide state or idle time.
pub fn should_hide_x11_cursor(hide: bool, idle_hide: bool, idle_elapsed: Duration) -> bool {
    hide || (idle_hide && idle_elapsed >= IDLE_CURSOR_HIDE)
}

pub(super) struct PeerXidGuard(Window);

impl PeerXidGuard {
    pub(super) fn register(win: Window) -> Self {
        if win != 0 {
            let mut list = lock(&PEER_XIDS);
            if !list.contains(&win) {
                list.push(win);
            }
            PEER_FOCUSED.store(true, Ordering::Release);
        }
        Self(win)
    }
}

impl Drop for PeerXidGuard {
    fn drop(&mut self) {
        if self.0 != 0 {
            let mut list = lock(&PEER_XIDS);
            list.retain(|&w| w != self.0);
            if list.is_empty() && WAYLAND_WINDOWS.load(Ordering::Acquire) == 0 {
                PEER_FOCUSED.store(true, Ordering::Release);
                lock(&SESSION_PIDS).clear();
            }
        }
    }
}

pub(super) fn is_peer_xid(win: Window) -> bool {
    win != 0 && lock(&PEER_XIDS).contains(&win)
}

/// Returns true for transient X11 `FocusOut` modes (`NotifyGrab` / `NotifyUngrab`)
/// triggered by WM/compositor grabs that should not wipe held keys.
pub(super) fn should_ignore_focus_out_mode(mode: c_int) -> bool {
    mode == NOTIFY_GRAB || mode == NOTIFY_UNGRAB
}

/// Returns true for X11 `FocusIn` events that do not represent a genuine keyboard focus
/// transition (`NotifyGrab` / `NotifyUngrab` / `NotifyPointer`), preventing hover or
/// transient WM grabs from falsely marking PeerParty as foreground in Desktop Mode.
pub(super) fn should_ignore_focus_in(mode: c_int, detail: c_int) -> bool {
    mode == NOTIFY_GRAB || mode == NOTIFY_UNGRAB || detail == NOTIFY_POINTER
}

/// Parses the parent PID (`ppid`, field 4) from a Linux `/proc/<pid>/stat` line, handling
/// process names that contain spaces or parentheses.
pub(super) fn parse_proc_ppid(stat: &str) -> Option<u32> {
    let after_comm = stat.rsplit_once(')')?.1;
    after_comm
        .split_whitespace()
        .nth(1)?
        .parse::<u32>()
        .ok()
        .filter(|&p| p > 0)
}

/// Returns true if `pid` matches `session_pids` directly or via up to 16 parent-process hops
/// (handling Steam Linux Runtime / Proton / Wine launcher -> game process trees).
pub(super) fn pid_in_session_tree(
    pid: u32,
    session_pids: &[u32],
    mut read_ppid: impl FnMut(u32) -> Option<u32>,
) -> bool {
    if pid == 0 || session_pids.is_empty() {
        return false;
    }
    let mut cur = pid;
    for _ in 0..16 {
        if session_pids.contains(&cur) {
            return true;
        }
        let Some(ppid) = read_ppid(cur) else {
            return false;
        };
        if ppid <= 1 || ppid == cur {
            return false;
        }
        cur = ppid;
    }
    false
}

pub(super) fn is_session_pid(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let self_pid = std::process::id();
    if pid == self_pid {
        return true;
    }
    let mut pids = lock(&SESSION_PIDS).clone();
    if !pids.contains(&self_pid) {
        pids.push(self_pid);
    }
    pid_in_session_tree(pid, &pids, |p| {
        std::fs::read_to_string(format!("/proc/{p}/stat"))
            .ok()
            .as_deref()
            .and_then(parse_proc_ppid)
    })
}

fn window_belongs_to_peer_or_session(
    x: &X,
    dpy: *mut Display,
    win: Window,
    net_wm_pid: Atom,
) -> bool {
    is_peer_xid(win) || window_net_wm_pid(x, dpy, win, net_wm_pid).is_some_and(is_session_pid)
}

/// Resolves whether `focus_win` is a PeerParty compositor window, a child of one,
/// a WM-reparented frame (e.g. KWin in SteamOS Desktop Mode) containing one, or an active
/// session game window (so mapping a Proton/Wine copy does not kill overlays or `ShellUi`).
pub(super) fn focus_belongs_to_peer(
    x: &X,
    dpy: *mut Display,
    focus_win: Window,
    net_wm_pid: Atom,
) -> bool {
    if focus_win <= 1 {
        return false;
    }
    if window_belongs_to_peer_or_session(x, dpy, focus_win, net_wm_pid) {
        return true;
    }
    let (Some(query_tree), Some(xfree)) = (x.query_tree, x.xfree) else {
        return false;
    };
    // Walk up ancestors (bounded) in case `focus_win` is an inner subwindow of a peer.
    let mut cur = focus_win;
    for _ in 0..8 {
        let mut root: Window = 0;
        let mut parent: Window = 0;
        let mut children: *mut Window = std::ptr::null_mut();
        let mut nchildren: c_uint = 0;
        // SAFETY: `dpy` is a valid X11 display connection and all out-pointers are stack locals.
        let ok = unsafe {
            query_tree(
                dpy,
                cur,
                &mut root,
                &mut parent,
                &mut children,
                &mut nchildren,
            )
        };
        if ok != 0 {
            if cur == focus_win && !children.is_null() && nchildren > 0 {
                // Check direct children in case `focus_win` is a WM frame reparenting a peer or game window.
                // SAFETY: `XQueryTree` succeeded with non-null `children` of length `nchildren`.
                let slice = unsafe { std::slice::from_raw_parts(children, nchildren as usize) };
                if slice
                    .iter()
                    .any(|&c| window_belongs_to_peer_or_session(x, dpy, c, net_wm_pid))
                {
                    // SAFETY: `children` was allocated by `XQueryTree` and is freed once.
                    unsafe { xfree(children.cast()) };
                    return true;
                }
            }
            if !children.is_null() {
                // SAFETY: `children` was allocated by `XQueryTree` and is freed once.
                unsafe { xfree(children.cast()) };
            }
        } else {
            break;
        }
        if parent == 0 || parent == root || parent == cur {
            break;
        }
        if window_belongs_to_peer_or_session(x, dpy, parent, net_wm_pid) {
            return true;
        }
        cur = parent;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_wayland_focus_seq_does_not_overwrite_newer_transition() {
        let _test_guard = lock(&FOCUS_TEST_LOCK);
        let stale_seq = {
            let _focus_guard = lock(&WAYLAND_FOCUS_LOCK);
            WAYLAND_FOCUSED_MASK.store(0, Ordering::Release);
            PEER_FOCUSED.store(false, Ordering::Release);
            let stale = WAYLAND_FOCUS_SEQ.fetch_add(1, Ordering::AcqRel) + 1;
            // Simulate a newer Enter+Leave transition to an external app that left
            // `WAYLAND_FOCUSED_MASK == 0` and `PEER_FOCUSED == false`.
            WAYLAND_FOCUS_SEQ.fetch_add(1, Ordering::AcqRel);
            stale
        };
        assert_eq!(
            commit_wayland_focus_if_current(stale_seq, true, false),
            None
        );
        assert!(!PEER_FOCUSED.load(Ordering::Acquire));

        let cur_seq = {
            let _focus_guard = lock(&WAYLAND_FOCUS_LOCK);
            WAYLAND_FOCUS_SEQ.load(Ordering::Acquire)
        };
        let committed = commit_wayland_focus_if_current(cur_seq, true, false);
        assert_eq!(committed, Some((0, false, true)));
        assert!(PEER_FOCUSED.load(Ordering::Acquire));
    }

    #[test]
    fn non_last_wayland_guard_drop_preserves_in_flight_leave_seq() {
        let _test_guard = lock(&FOCUS_TEST_LOCK);
        let g0 = WaylandWindowGuard::register(0);
        let g1 = WaylandWindowGuard::register(1);
        let leave_seq = {
            let _focus_guard = lock(&WAYLAND_FOCUS_LOCK);
            WAYLAND_FOCUSED_MASK.store(0, Ordering::Release);
            PEER_FOCUSED.store(true, Ordering::Release);
            WAYLAND_FOCUS_SEQ.fetch_add(1, Ordering::AcqRel) + 1
        };
        // Closing one of two Wayland windows does not reset PEER_FOCUSED, so an in-flight
        // Leave probe must still be able to commit `PEER_FOCUSED = false`.
        drop(g0);
        assert_eq!(
            commit_wayland_focus_if_current(leave_seq, false, false),
            Some((0, true, false))
        );
        assert!(!PEER_FOCUSED.load(Ordering::Acquire));

        // Closing the final Wayland window resets PEER_FOCUSED = true and invalidates any
        // prior in-flight Leave sequence so it cannot clobber teardown state.
        let final_leave_seq = {
            let _focus_guard = lock(&WAYLAND_FOCUS_LOCK);
            WAYLAND_FOCUS_SEQ.fetch_add(1, Ordering::AcqRel) + 1
        };
        drop(g1);
        assert_eq!(
            commit_wayland_focus_if_current(final_leave_seq, false, false),
            None
        );
        assert!(PEER_FOCUSED.load(Ordering::Acquire));
    }
}
