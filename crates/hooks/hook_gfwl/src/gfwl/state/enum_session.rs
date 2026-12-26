//! GFWL enumerators (`XEnumerate` / friends / presence) and LAN-backed sessions.

use peerparty_core::sync::traced;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::LazyLock;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use peerparty_core::{Attr, Event, Lobby, Permission, Query, Value};

use super::{
    ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_PARAMETER, ERROR_NO_MORE_FILES, ERROR_SUCCESS,
    NEXT_HANDLE, XNET_XNKID_MASK, XNET_XNKID_ONLINE_PEER, alloc_handle, complete_overlapped,
    create_key, fill_title_xnaddr, fill_xnaddr, local_xuid, peer_v4, peer_xuid,
};
use crate::gfwl::lock_sdk;
use crate::log;
use crate::net;

#[derive(Clone)]
pub enum EnumKind {
    Friends {
        items: Vec<(u64, String)>,
        pos: usize,
    },
    Presence {
        items: Vec<u64>,
        pos: usize,
    },
    Empty,
}

pub(super) static ENUMS: LazyLock<traced::Mutex<HashMap<usize, EnumKind>>> =
    LazyLock::new(|| traced::Mutex::new("gfwl.state.enums", Default::default()));

pub fn create_empty_enum(buf_size: *mut u32, out_handle: *mut usize) -> u32 {
    if !buf_size.is_null() {
        // SAFETY: Caller supplied a non-null `pcbBuffer` out-pointer.
        unsafe { buf_size.write_unaligned(64) };
    }
    let h = alloc_handle();
    lock_sdk(&ENUMS, "gfwl.state.enums").insert(h, EnumKind::Empty);
    if !out_handle.is_null() {
        // SAFETY: Caller supplied a non-null `phEnum` out-pointer.
        unsafe { out_handle.write_unaligned(h) };
    }
    ERROR_SUCCESS
}

pub fn create_friends_enum(buf_size: *mut u32, out_handle: *mut usize) -> u32 {
    const XONLINE_FRIEND_SIZE: usize = 200;
    let items: Vec<(u64, String)> = net::lan()
        .map(|l| {
            l.peers()
                .into_iter()
                .map(|(id, name)| (peer_xuid(id), name))
                .collect()
        })
        .unwrap_or_default();
    if !buf_size.is_null() {
        let needed = items.len().max(1).saturating_mul(XONLINE_FRIEND_SIZE) as u32;
        // SAFETY: Caller supplied a non-null `pcbBuffer` out-pointer.
        unsafe { buf_size.write_unaligned(needed) };
    }
    let h = alloc_handle();
    lock_sdk(&ENUMS, "gfwl.state.enums").insert(h, EnumKind::Friends { items, pos: 0 });
    if !out_handle.is_null() {
        // SAFETY: Caller supplied a non-null `phEnum` out-pointer.
        unsafe { out_handle.write_unaligned(h) };
    }
    ERROR_SUCCESS
}

pub fn create_presence_enum(xuids: &[u64], buf_size: *mut u32, out_handle: *mut usize) -> u32 {
    const XONLINE_PRESENCE_SIZE: usize = 160;
    let items: Vec<u64> = if !xuids.is_empty() {
        xuids.iter().copied().take(100).collect()
    } else {
        net::lan()
            .map(|l| l.peers().into_iter().map(|(id, _)| peer_xuid(id)).collect())
            .unwrap_or_default()
    };
    if !buf_size.is_null() {
        let needed = items.len().max(1).saturating_mul(XONLINE_PRESENCE_SIZE) as u32;
        // SAFETY: Caller supplied a non-null `pcbBuffer` out-pointer.
        unsafe { buf_size.write_unaligned(needed) };
    }
    let h = alloc_handle();
    lock_sdk(&ENUMS, "gfwl.state.enums").insert(h, EnumKind::Presence { items, pos: 0 });
    if !out_handle.is_null() {
        // SAFETY: Caller supplied a non-null `phEnum` out-pointer.
        unsafe { out_handle.write_unaligned(h) };
    }
    ERROR_SUCCESS
}

/// Reads the next page of items from an enumerator handle.
///
/// # Safety
/// - If `buf` is non-null, it must be valid for writes of at least `buf_len` bytes.
/// - If `count_out` is non-null, it must be valid for a `u32` write.
/// - If `overlapped` is non-null, it must point to a valid 28-byte writable `XOVERLAPPED` struct.
pub unsafe fn enumerate(
    handle: usize,
    buf: *mut u8,
    buf_len: u32,
    count_out: *mut u32,
    overlapped: *mut c_void,
) -> u32 {
    let mut enums = lock_sdk(&ENUMS, "gfwl.state.enums");
    let Some(kind) = enums.get_mut(&handle) else {
        drop(enums);
        if !count_out.is_null() {
            // SAFETY: Caller guarantees non-null `count_out` is writable for a `u32`.
            unsafe { count_out.write_unaligned(0) };
        }
        // SAFETY: Caller guarantees `overlapped` is null or a valid 28-byte `XOVERLAPPED`.
        return unsafe { complete_overlapped(overlapped, ERROR_NO_MORE_FILES, 0) };
    };
    let (status, written) = match kind {
        EnumKind::Empty => (ERROR_NO_MORE_FILES, 0u32),
        EnumKind::Presence { items, pos } => {
            const ENTRY_SIZE: usize = 160;
            let cap = (buf_len as usize) / ENTRY_SIZE;
            if *pos < items.len() && (buf.is_null() || cap == 0) {
                (ERROR_INSUFFICIENT_BUFFER, 0u32)
            } else {
                let mut n = 0usize;
                if !buf.is_null() && cap > 0 {
                    while *pos < items.len() && n < cap {
                        let xuid = items[*pos];
                        // SAFETY: `n < cap` guarantees `(n + 1) * ENTRY_SIZE <= buf_len`.
                        let dst = unsafe { buf.add(n * ENTRY_SIZE) };
                        // SAFETY: `dst` has `ENTRY_SIZE` writable bytes inside `buf`.
                        unsafe {
                            std::ptr::write_bytes(dst, 0, ENTRY_SIZE);
                            dst.cast::<u64>().write_unaligned(xuid);
                            dst.add(8)
                                .cast::<u32>()
                                .write_unaligned(0x0000_0001 | 0x0000_0002);
                        }
                        *pos += 1;
                        n += 1;
                    }
                }
                let st = if n == 0 {
                    ERROR_NO_MORE_FILES
                } else {
                    ERROR_SUCCESS
                };
                (st, n as u32)
            }
        }
        EnumKind::Friends { items, pos } => {
            const ENTRY_SIZE: usize = 200;
            let cap = (buf_len as usize) / ENTRY_SIZE;
            if *pos < items.len() && (buf.is_null() || cap == 0) {
                (ERROR_INSUFFICIENT_BUFFER, 0u32)
            } else {
                let mut n = 0usize;
                if !buf.is_null() && cap > 0 {
                    while *pos < items.len() && n < cap {
                        let (xuid, name) = &items[*pos];
                        // SAFETY: `n < cap` guarantees `(n + 1) * ENTRY_SIZE <= buf_len`.
                        let dst = unsafe { buf.add(n * ENTRY_SIZE) };
                        // SAFETY: `dst` has `ENTRY_SIZE` writable bytes inside `buf`.
                        unsafe {
                            std::ptr::write_bytes(dst, 0, ENTRY_SIZE);
                            dst.cast::<u64>().write_unaligned(*xuid);
                            crate::sys::ffi::copy_cstr(dst.add(8), 16, name);
                            dst.add(24)
                                .cast::<u32>()
                                .write_unaligned(0x0000_0001 | 0x0000_0002);
                        }
                        *pos += 1;
                        n += 1;
                    }
                }
                let st = if n == 0 {
                    ERROR_NO_MORE_FILES
                } else {
                    ERROR_SUCCESS
                };
                (st, n as u32)
            }
        }
    };
    drop(enums);
    if !count_out.is_null() {
        // SAFETY: Caller guarantees non-null `count_out` is writable for a `u32`.
        unsafe { count_out.write_unaligned(written) };
    }
    // SAFETY: Caller guarantees `overlapped` is null or a valid 28-byte `XOVERLAPPED`.
    unsafe { complete_overlapped(overlapped, status, written) }
}

// --- Sessions (backed by PeerParty LAN lobbies) -----------------------------------------

#[derive(Clone)]
pub struct SessionState {
    pub lobby_id: Option<String>,
}

pub(super) static SESSIONS: LazyLock<traced::Mutex<HashMap<usize, SessionState>>> =
    LazyLock::new(|| traced::Mutex::new("gfwl.state.sessions", Default::default()));

/// Creates a host or client GFWL session backed by a PeerParty LAN lobby.
///
/// # Safety
/// - If `nonce_out` is non-null, it must be valid for a `u64` write.
/// - If `info` is non-null, it must point to a valid 60-byte `XSESSION_INFO` (writable for host).
/// - If `out_handle` is non-null, it must be valid for a `usize` write.
/// - If `overlapped` is non-null, it must point to a valid 28-byte writable `XOVERLAPPED`.
pub unsafe fn session_create(
    flags: u32,
    max_public: u32,
    max_private: u32,
    nonce_out: *mut u64,
    info: *mut c_void,
    overlapped: *mut c_void,
    out_handle: *mut usize,
) -> u32 {
    let is_host = flags & 0x01 != 0;
    let session_id = if is_host {
        let mut bytes =
            (local_xuid() ^ ((NEXT_HANDLE.load(Ordering::Relaxed) as u64) << 32)).to_le_bytes();
        bytes[0] = (bytes[0] & !XNET_XNKID_MASK) | XNET_XNKID_ONLINE_PEER;
        let sid = u64::from_le_bytes(bytes);
        if !info.is_null() {
            let base = info.cast::<u8>();
            // SAFETY: Caller guarantees non-null `info` holds a writable 60-byte `XSESSION_INFO`.
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), base, 8);
                fill_title_xnaddr(base.add(8));
                let _ = create_key(std::ptr::null_mut(), base.add(44));
            }
        }
        sid
    } else if !info.is_null() {
        // Non-host XSessionCreate receives the host's XSESSION_INFO as an input; never overwrite it.
        // SAFETY: Caller guarantees non-null `info` holds a readable 60-byte `XSESSION_INFO`.
        unsafe { info.cast::<u64>().read_unaligned() }
    } else {
        local_xuid()
    };
    if !nonce_out.is_null() {
        // SAFETY: Caller guarantees non-null `nonce_out` is writable for a `u64`.
        unsafe { nonce_out.write_unaligned(session_id) };
    }
    let mut lobby_id = None;
    if is_host && let Some(lan) = net::lan() {
        let max = max_public.saturating_add(max_private).clamp(2, 64);
        let lobby = Lobby {
            id: String::new(),
            namespace: "gfwl.session".into(),
            owner: lan.me(),
            bucket: String::new(),
            max_members: max,
            permission: Permission::Public,
            allow_invites: true,
            host_migration: false,
            join_by_id: true,
            attrs: vec![Attr {
                key: "gfwl_sid".into(),
                value: Value::Str(format!("{session_id:016x}")),
                public: true,
            }],
            members: Vec::new(),
            claim: Default::default(),
        };
        if let Ok(created) = lan.create_lobby(lobby) {
            log!(
                "gfwl: XSessionCreate host lobby={} sid={session_id:016x}",
                created.id
            );
            lobby_id = Some(created.id);
        }
    }
    let h = alloc_handle();
    lock_sdk(&SESSIONS, "gfwl.state.sessions").insert(h, SessionState { lobby_id });
    if !out_handle.is_null() {
        // SAFETY: Caller guarantees non-null `out_handle` is writable for a `usize`.
        unsafe { out_handle.write_unaligned(h) };
    }
    // SAFETY: Caller guarantees `overlapped` is null or a valid 28-byte `XOVERLAPPED`.
    unsafe { complete_overlapped(overlapped, ERROR_SUCCESS, 0) }
}

fn search_lan_sessions(max_results: u32) -> Vec<Lobby> {
    let Some(lan) = net::lan() else {
        return Vec::new();
    };
    net::subscribe(net::Front::Gfwl);
    let mut q = Query::new("gfwl.session");
    q.max_results = max_results.clamp(1, 100);
    let id = lan.search(q);
    let deadline = Instant::now() + Duration::from_millis(2500);
    let keep = |e: &Event| matches!(e, Event::SearchDone { .. } | Event::Invite { .. });
    while Instant::now() < deadline {
        let mine = |e: &Event| matches!(e, Event::SearchDone { search, .. } if *search == id);
        if let Some(Event::SearchDone { results, .. }) = net::take_one(net::Front::Gfwl, mine, keep)
        {
            return results;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let before = Instant::now();
        net::wait_events(net::Front::Gfwl, left);
        if before.elapsed() < Duration::from_millis(1) {
            let backoff =
                Duration::from_millis(5).min(deadline.saturating_duration_since(Instant::now()));
            if !backoff.is_zero() {
                std::thread::sleep(backoff);
            }
        }
    }
    lan.my_lobbies("gfwl.session")
}

/// Searches LAN sessions, optionally filtering by `filter_sid`, writing packed `XSESSION_SEARCHRESULT_HEADER`.
///
/// # Safety
/// - If `cb_buf` is non-null, it must be valid for read/write of a `u32`.
/// - If `results` is non-null, it must be valid for writes of at least `*cb_buf` bytes.
/// - If `overlapped` is non-null, it must point to a valid 28-byte writable `XOVERLAPPED`.
pub unsafe fn session_search_filtered(
    filter_sid: Option<u64>,
    max_results: u32,
    cb_buf: *mut u32,
    results: *mut c_void,
    overlapped: *mut c_void,
) -> u32 {
    const SEARCH_RESULT_SIZE: usize = 92;
    if cb_buf.is_null() {
        return ERROR_INVALID_PARAMETER;
    }
    let capped = max_results.min(100) as usize;
    let Some(max_needed) = capped
        .checked_mul(SEARCH_RESULT_SIZE)
        .and_then(|n| n.checked_add(8))
    else {
        return ERROR_INVALID_PARAMETER;
    };
    // SAFETY: Checked non-null above; caller guarantees readable `cb_buf`.
    let provided = unsafe { cb_buf.read_unaligned() } as usize;
    // Two-call size probe: answer from `max_results` immediately without blocking on a
    // LAN search (avoids double-blocking and TOCTOU size mismatches).
    if results.is_null() {
        // SAFETY: Checked non-null above; caller guarantees writable `cb_buf`.
        unsafe { cb_buf.write_unaligned(max_needed as u32) };
        return ERROR_INSUFFICIENT_BUFFER;
    }
    let query_limit = if filter_sid.is_some() {
        100
    } else {
        capped as u32
    };
    let mut lobbies = if capped == 0 {
        Vec::new()
    } else {
        search_lan_sessions(query_limit)
    };
    if let Some(want_sid) = filter_sid {
        lobbies.retain(|l| {
            let sid = l
                .attr("gfwl_sid")
                .and_then(|a| u64::from_str_radix(a.value.text().trim(), 16).ok())
                .unwrap_or_else(|| peer_xuid(l.owner));
            sid == want_sid
        });
    }
    let count = lobbies.len().min(capped);
    let Some(needed) = count
        .checked_mul(SEARCH_RESULT_SIZE)
        .and_then(|n| n.checked_add(8))
    else {
        return ERROR_INVALID_PARAMETER;
    };
    // SAFETY: Checked non-null above; caller guarantees writable `cb_buf`.
    unsafe { cb_buf.write_unaligned(needed as u32) };
    if provided < needed {
        return ERROR_INSUFFICIENT_BUFFER;
    }
    // SAFETY: `provided >= needed` and `results` is non-null, so `needed` bytes are writable.
    unsafe {
        let base = results.cast::<u8>();
        std::ptr::write_bytes(base, 0, needed);
        let hdr = base.cast::<u32>();
        hdr.add(0).write_unaligned(count as u32);
        hdr.add(1).write_unaligned(if count > 0 {
            base.add(8) as usize as u32
        } else {
            0
        });
        for (idx, lobby) in lobbies.iter().take(count).enumerate() {
            let entry = base.add(8 + idx * SEARCH_RESULT_SIZE);
            let sid = lobby
                .attr("gfwl_sid")
                .and_then(|a| u64::from_str_radix(a.value.text().trim(), 16).ok())
                .unwrap_or_else(|| peer_xuid(lobby.owner));
            let ip = peer_v4(lobby.owner);
            // XSESSION_INFO: +0 sessionID (8), +8 hostAddress XNADDR (36), +44 keyExchangeKey (16)
            std::ptr::copy_nonoverlapping(sid.to_le_bytes().as_ptr(), entry, 8);
            fill_xnaddr(entry.add(8), ip, peer_xuid(lobby.owner));
            let filled = lobby.members.len().min(lobby.max_members as usize) as u32;
            let open = lobby.max_members.saturating_sub(filled);
            entry.add(60).cast::<u32>().write_unaligned(open);
            entry.add(64).cast::<u32>().write_unaligned(0);
            entry.add(68).cast::<u32>().write_unaligned(filled);
            entry.add(72).cast::<u32>().write_unaligned(0);
        }
    }
    // SAFETY: Caller guarantees `overlapped` is null or a valid 28-byte `XOVERLAPPED`.
    unsafe { complete_overlapped(overlapped, ERROR_SUCCESS, count as u32) }
}

/// Searches all LAN sessions.
///
/// # Safety
/// Same requirements as [`session_search_filtered`].
pub unsafe fn session_search(
    max_results: u32,
    cb_buf: *mut u32,
    results: *mut c_void,
    overlapped: *mut c_void,
) -> u32 {
    // SAFETY: Caller guarantees the same pointer contracts as `session_search_filtered`.
    unsafe { session_search_filtered(None, max_results, cb_buf, results, overlapped) }
}

/// Leaves the LAN lobby associated with `session` and completes `overlapped`.
///
/// # Safety
/// - If `overlapped` is non-null, it must point to a valid 28-byte writable `XOVERLAPPED`.
pub unsafe fn session_delete(session: usize, overlapped: *mut c_void) -> u32 {
    let lobby_id = lock_sdk(&SESSIONS, "gfwl.state.sessions")
        .get_mut(&session)
        .and_then(|s| s.lobby_id.take());
    if let (Some(lid), Some(lan)) = (lobby_id, net::lan()) {
        let _ = lan.leave(&lid);
    }
    // SAFETY: Caller guarantees `overlapped` is null or a valid 28-byte `XOVERLAPPED`.
    unsafe { complete_overlapped(overlapped, ERROR_SUCCESS, 0) }
}
