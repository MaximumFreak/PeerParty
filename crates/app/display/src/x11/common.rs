//! Shared lock helper and process/window ownership registries for X11/Wayland focus and Gamescope.

use peerparty_base::sync::Mutex;

use super::ffi::Window;

/// Active X11 compositor window IDs across monitors so `FOCUS_OUT` when switching focus
/// between two PeerParty compositor windows does not wipe held keys.
pub(super) static PEER_XIDS: Mutex<Vec<Window>> = Mutex::new(Vec::new());

/// Active game instance PIDs belonging to this session so a newly mapped Proton/Wine game
/// window receiving X11 focus in Desktop Mode does not falsely mark PeerParty unfocused.
pub(super) static SESSION_PIDS: Mutex<Vec<u32>> = Mutex::new(Vec::new());

pub(crate) fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock()
}

pub(super) fn is_peer_xid(win: Window) -> bool {
    win != 0 && lock(&PEER_XIDS).contains(&win)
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
