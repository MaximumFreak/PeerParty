use super::state::*;
use windows_sys::Win32::Foundation::{STILL_ACTIVE, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_ALL_ACCESS, MapViewOfFile, PAGE_READWRITE,
};
use windows_sys::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcessId, GetExitCodeProcess, OpenProcess,
    PROCESS_QUERY_LIMITED_INFORMATION, ReleaseMutex, WaitForSingleObject,
};

// --- Shared-memory board operations ---------------------------------------------------

pub(super) fn open_board(game_key: &str) -> Option<BoardMapping> {
    let tag = format!(
        "{:016x}",
        peerparty_core::hash::fnv1a64(game_key.as_bytes())
    );
    let shm_name = peerparty_core::wide_str(&format!("Local\\peerparty-vlan-{tag}"));
    let mtx_name = peerparty_core::wide_str(&format!("Local\\peerparty-vlan-mtx-{tag}"));
    // SAFETY: `mtx_name` is a NUL-terminated UTF-16 string valid for the call.
    let mutex = unsafe { CreateMutexW(std::ptr::null(), 0, mtx_name.as_ptr()) };
    if mutex.is_null() || mutex == INVALID_HANDLE_VALUE {
        return None;
    }
    let size = size_of::<VlanBoardShm>() as u32;
    // SAFETY: `shm_name` is a NUL-terminated UTF-16 string and `size` fits in `u32`.
    let mapping = unsafe {
        CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            std::ptr::null(),
            PAGE_READWRITE,
            0,
            size,
            shm_name.as_ptr(),
        )
    };
    if mapping.is_null() || mapping == INVALID_HANDLE_VALUE {
        // SAFETY: `mutex` is a valid non-null handle owned by this function on failure.
        unsafe { CloseHandle(mutex) };
        return None;
    }
    // SAFETY: `mapping` is a valid file mapping of at least `size` bytes.
    let view = unsafe { MapViewOfFile(mapping, FILE_MAP_ALL_ACCESS, 0, 0, size as usize) };
    if view.Value.is_null() {
        // SAFETY: `mapping` and `mutex` are valid handles owned by this function on failure.
        unsafe {
            CloseHandle(mapping);
            CloseHandle(mutex);
        }
        return None;
    }
    let b = BoardMapping {
        _mapping: mapping,
        mutex,
        ptr: view.Value.cast(),
    };
    with_board(&b, |shm| {
        if shm.magic != BOARD_MAGIC || shm.version != BOARD_VERSION {
            // SAFETY: Holding `b.mutex`; `shm` points to a mapped `VlanBoardShm` region.
            unsafe { std::ptr::write_bytes(shm as *mut VlanBoardShm, 0, 1) };
            shm.magic = BOARD_MAGIC;
            shm.version = BOARD_VERSION;
        }
    });
    Some(b)
}

struct BoardMutexGuard(HANDLE);

impl Drop for BoardMutexGuard {
    fn drop(&mut self) {
        // SAFETY: `self.0` is the mutex acquired by `WaitForSingleObject` in `with_board`.
        unsafe { ReleaseMutex(self.0) };
    }
}

pub(super) fn with_board<R>(b: &BoardMapping, f: impl FnOnce(&mut VlanBoardShm) -> R) -> Option<R> {
    // SAFETY: `b.mutex` is a valid mutex handle kept alive for the lifetime of `b`.
    let w = unsafe { WaitForSingleObject(b.mutex, 200) };
    if w != WAIT_OBJECT_0 && w != WAIT_ABANDONED {
        return None;
    }
    let _guard = BoardMutexGuard(b.mutex);
    // SAFETY: `b.mutex` provides cross-process exclusive access to the mapped `VlanBoardShm`.
    Some(f(unsafe { &mut *b.ptr }))
}

pub(super) fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    // SAFETY: `GetCurrentProcessId` takes no parameters and has no preconditions.
    if pid == unsafe { GetCurrentProcessId() } {
        return true;
    }
    // SAFETY: `OpenProcess` is safe to call with any non-zero PID.
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if h.is_null() {
        return false;
    }
    let mut code = 0u32;
    // SAFETY: `h` is a valid process handle and `code` is a writable `u32`.
    let ok = unsafe { GetExitCodeProcess(h, &mut code) } != 0 && code == STILL_ACTIVE as u32;
    // SAFETY: `h` is a valid handle owned by this function.
    unsafe { CloseHandle(h) };
    ok
}

pub(super) fn prune_slot(s: &mut SlotEntry) -> bool {
    let mut any = false;
    for p in &mut s.pids {
        if *p != 0 {
            if pid_alive(*p) {
                any = true;
            } else {
                *p = 0;
            }
        }
    }
    if !any {
        *s = SlotEntry {
            pids: [0; MAX_SLOT_PIDS],
            peer_id: [0; 16],
            virtual_ip: [0; 4],
            backing_ip: [0; 4],
            udp_ports: [0; MAX_PORTS],
            tcp_ports: [0; MAX_PORTS],
            loopback_udp_ports: [0; MAX_PORTS],
            loopback_tcp_ports: [0; MAX_PORTS],
            mcast: [McastEntry::default(); MAX_MCAST],
        };
    }
    any
}

pub(super) fn claim_slot(
    board: Option<&BoardMapping>,
    preferred: Option<u32>,
    dedicated: bool,
) -> u32 {
    if dedicated {
        let fallback = (MAX_SLOTS - 1) as u32;
        let Some(b) = board else {
            return fallback;
        };
        // SAFETY: `GetCurrentProcessId` takes no parameters and has no preconditions.
        let pid = unsafe { GetCurrentProcessId() };
        return with_board(b, |shm| {
            for (i, s) in shm.slots.iter_mut().enumerate().rev() {
                if !prune_slot(s) {
                    s.pids[0] = pid;
                    return i as u32;
                }
            }
            fallback
        })
        .unwrap_or(fallback);
    }
    if let Some(s) = preferred {
        if let Some(b) = board
            && (s as usize) < MAX_SLOTS
        {
            // SAFETY: `GetCurrentProcessId` takes no parameters and has no preconditions.
            let pid = unsafe { GetCurrentProcessId() };
            with_board(b, |shm| {
                let Some(entry) = shm.slots.get_mut(s as usize) else {
                    return;
                };
                prune_slot(entry);
                if !entry.pids.contains(&pid)
                    && let Some(empty) = entry.pids.iter_mut().find(|p| **p == 0)
                {
                    *empty = pid;
                }
            });
        }
        return s;
    }
    let Some(b) = board else { return 0 };
    // SAFETY: `GetCurrentProcessId` takes no parameters and has no preconditions.
    let pid = unsafe { GetCurrentProcessId() };
    with_board(b, |shm| {
        for (i, s) in shm.slots.iter_mut().enumerate() {
            if !prune_slot(s) {
                s.pids[0] = pid;
                return i as u32;
            }
        }
        0
    })
    .unwrap_or(0)
}

pub(super) fn register_in_board(
    b: &BoardMapping,
    slot: usize,
    peer_id: PeerId,
    virtual_ip: Ipv4Addr,
    backing_ip: Ipv4Addr,
) {
    // SAFETY: `GetCurrentProcessId` takes no parameters and has no preconditions.
    let pid = unsafe { GetCurrentProcessId() };
    with_board(b, |shm| {
        let Some(s) = shm.slots.get_mut(slot) else {
            return;
        };
        prune_slot(s);
        if !s.pids.contains(&pid)
            && let Some(empty) = s.pids.iter_mut().find(|p| **p == 0)
        {
            *empty = pid;
        }
        s.peer_id = peer_id.0;
        s.virtual_ip = virtual_ip.octets();
        s.backing_ip = backing_ip.octets();
    });
}

pub(super) fn unregister_from_board(b: &BoardMapping, slot: usize) {
    // SAFETY: `GetCurrentProcessId` takes no parameters and has no preconditions.
    let pid = unsafe { GetCurrentProcessId() };
    with_board(b, |shm| {
        let Some(s) = shm.slots.get_mut(slot) else {
            return;
        };
        for p in &mut s.pids {
            if *p == pid {
                *p = 0;
            }
        }
        prune_slot(s);
    });
}

pub(super) fn board_port_op(st: &State, is_udp: bool, loopback: bool, port: u16, add: bool) {
    if port == 0 {
        return;
    }
    let Some(b) = &st.board else { return };
    with_board(b, |shm| {
        let Some(s) = shm.slots.get_mut(st.slot as usize) else {
            return;
        };
        let arr = match (is_udp, loopback) {
            (true, false) => &mut s.udp_ports,
            (false, false) => &mut s.tcp_ports,
            (true, true) => &mut s.loopback_udp_ports,
            (false, true) => &mut s.loopback_tcp_ports,
        };
        if add {
            if !arr.contains(&port)
                && let Some(empty) = arr.iter_mut().find(|p| **p == 0)
            {
                *empty = port;
            }
        } else {
            for p in arr.iter_mut() {
                if *p == port {
                    *p = 0;
                }
            }
            if is_udp && !loopback {
                for e in &mut s.mcast {
                    if e.port == port {
                        *e = McastEntry::default();
                    }
                }
            }
        }
    });
    // Force next snapshot read to refresh.
    st.snap.lock().0 = None;
}

pub(super) fn board_mcast_op(st: &State, group: Ipv4Addr, port: u16, add: bool) {
    if port == 0 {
        return;
    }
    let Some(b) = &st.board else { return };
    let g = group.octets();
    with_board(b, |shm| {
        let Some(s) = shm.slots.get_mut(st.slot as usize) else {
            return;
        };
        if add {
            if !s.mcast.iter().any(|e| e.group == g && e.port == port)
                && let Some(empty) = s.mcast.iter_mut().find(|e| e.port == 0)
            {
                *empty = McastEntry {
                    group: g,
                    port,
                    _pad: 0,
                };
            }
        } else {
            for e in &mut s.mcast {
                if e.group == g && e.port == port {
                    *e = McastEntry::default();
                }
            }
        }
    });
    st.snap.lock().0 = None;
}

pub(super) fn with_snapshot<R>(st: &State, force: bool, f: impl FnOnce(&[SlotSnap]) -> R) -> R {
    {
        let g = crate::sys::lock(&st.snap);
        if !force && g.0.is_some_and(|t| t.elapsed() < SNAPSHOT_TTL) && !g.1.is_empty() {
            return f(&g.1);
        }
    }
    let Some(b) = &st.board else {
        let single = [SlotSnap {
            slot: st.slot as usize,
            peer_id: st.peer_id,
            virtual_ip: st.virtual_ip,
            backing_ip: st.backing_ip,
            udp_ports: Vec::new(),
            tcp_ports: Vec::new(),
            loopback_udp_ports: Vec::new(),
            loopback_tcp_ports: Vec::new(),
            mcast: Vec::new(),
        }];
        return f(&single);
    };
    let Some(fresh) = with_board(b, |shm| {
        let mut out = Vec::new();
        for (i, s) in shm.slots.iter_mut().enumerate() {
            let live = s.pids.iter().any(|&p| p != 0) && (i == st.slot as usize || prune_slot(s));
            if !live || s.backing_ip == [0; 4] {
                continue;
            }
            out.push(SlotSnap {
                slot: i,
                peer_id: PeerId(s.peer_id),
                virtual_ip: Ipv4Addr::from(s.virtual_ip),
                backing_ip: Ipv4Addr::from(s.backing_ip),
                udp_ports: s.udp_ports.iter().copied().filter(|&p| p != 0).collect(),
                tcp_ports: s.tcp_ports.iter().copied().filter(|&p| p != 0).collect(),
                loopback_udp_ports: s
                    .loopback_udp_ports
                    .iter()
                    .copied()
                    .filter(|&p| p != 0)
                    .collect(),
                loopback_tcp_ports: s
                    .loopback_tcp_ports
                    .iter()
                    .copied()
                    .filter(|&p| p != 0)
                    .collect(),
                mcast: s
                    .mcast
                    .iter()
                    .filter(|e| e.port != 0)
                    .map(|e| (Ipv4Addr::from(e.group), e.port))
                    .collect(),
            });
        }
        out
    }) else {
        let g = crate::sys::lock(&st.snap);
        return f(&g.1);
    };
    let mut g = crate::sys::lock(&st.snap);
    g.0 = Some(Instant::now());
    g.1 = fresh;
    f(&g.1)
}
