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

/// Returns true if `pid` matches `session_pids` directly or via up to 16 parent-process hops
/// (handling Steam Linux Runtime / Proton / Wine launcher -> game process trees).
#[cfg(test)]
pub(super) fn pid_in_session_tree(
    pid: u32,
    session_pids: &[u32],
    read_ppid: impl FnMut(u32) -> Option<u32>,
) -> bool {
    pid_in_session_tree_with_self(pid, 0, session_pids, read_ppid)
}

fn pid_in_session_tree_with_self(
    pid: u32,
    self_pid: u32,
    session_pids: &[u32],
    mut read_ppid: impl FnMut(u32) -> Option<u32>,
) -> bool {
    if pid == 0 || (self_pid == 0 && session_pids.is_empty()) {
        return false;
    }
    let mut cur = pid;
    for _ in 0..16 {
        if (self_pid != 0 && cur == self_pid) || session_pids.contains(&cur) {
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

pub(super) fn snapshot_session_pids() -> Vec<u32> {
    lock(&SESSION_PIDS).clone()
}

pub(super) fn snapshot_session_pids_into(out: &mut Vec<u32>) {
    out.clear();
    out.extend_from_slice(&lock(&SESSION_PIDS));
}

pub(super) fn is_session_pid_in(pid: u32, self_pid: u32, session_pids: &[u32]) -> bool {
    if pid == 0 {
        return false;
    }
    if self_pid != 0 && pid == self_pid {
        return true;
    }
    pid_in_session_tree_with_self(pid, self_pid, session_pids, |p| {
        std::fs::read_to_string(format!("/proc/{p}/stat"))
            .ok()
            .as_deref()
            .and_then(peerparty_rt::os::linux::parse_proc_ppid)
    })
}

#[cfg(test)]
pub(super) fn is_session_pid(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let self_pid = std::process::id();
    if pid == self_pid {
        return true;
    }
    let pids = snapshot_session_pids();
    is_session_pid_in(pid, self_pid, &pids)
}
