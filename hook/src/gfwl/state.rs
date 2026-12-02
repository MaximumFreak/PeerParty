//! Shared state for the Games for Windows Live (`xlive.dll`) stand-in: local
//! identity, notification queue, overlapped completion, enumerators, XNet/LAN session
//! mapping, and protected buffers.

use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use peerparty_core::{Attr, Event, Lobby, PeerId, Permission, Query, Value};
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Threading::SetEvent;

use crate::log;
use crate::net;

pub const ERROR_SUCCESS: u32 = 0;
pub const ERROR_IO_PENDING: u32 = 997;
pub const ERROR_NO_MORE_FILES: u32 = 18;
pub const ERROR_INVALID_PARAMETER: u32 = 87;
pub const ERROR_FILE_NOT_FOUND: u32 = 2;
pub const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
pub const E_INVALIDARG: u32 = 0x8007_0057;
pub const HRESULT_INSUFFICIENT_BUFFER: u32 = 0x8007_007A;
pub const INVALID_HANDLE_VALUE: usize = usize::MAX;

pub const XNOTIFY_SYS_SIGNINCHANGED: u32 = 0x0000_000A;
pub const XNOTIFY_SYS_UI: u32 = 0x0000_0009;
pub const XNOTIFY_LIVE_CONNECTIONCHANGED: u32 = 0x0001_0001;

pub const XUSER_SIGNIN_STATE_SIGNED_IN_TO_LIVE: u32 = 2;
pub const XNET_CONNECT_STATUS_CONNECTED: u32 = 2;
pub const XONLINE_NAT_OPEN: u32 = 1;

static INITIALIZED: AtomicBool = AtomicBool::new(false);
static NEXT_HANDLE: AtomicU32 = AtomicU32::new(0x4746_0001);

fn alloc_handle() -> usize {
    NEXT_HANDLE.fetch_add(1, Ordering::Relaxed) as usize
}

/// Deterministic local XUID derived from PeerParty's PeerId (outside real XUID ranges).
pub fn local_xuid() -> u64 {
    net::lan().map_or(0x0009_0000_0000_0001, |l| peer_xuid(l.me()))
}

/// Converts a PeerParty PeerId to a synthetic XUID.
pub fn peer_xuid(peer: PeerId) -> u64 {
    let low = u32::from_le_bytes([peer.0[0], peer.0[1], peer.0[2], peer.0[3]]) as u64;
    0x0009_0000_0000_0000 | low.max(1)
}

pub fn local_name() -> String {
    if let Some(l) = net::lan() {
        let name = l.name();
        if !name.is_empty() {
            return name.to_string();
        }
    }
    "Player".to_string()
}

// --- Notifications ----------------------------------------------------------------------

struct NotifyState {
    listeners: HashMap<usize, u64>,
    queue: VecDeque<(u32, u32)>,
}

static NOTIFY: LazyLock<Mutex<NotifyState>> = LazyLock::new(|| {
    Mutex::new(NotifyState {
        listeners: HashMap::new(),
        queue: VecDeque::new(),
    })
});

pub fn mark_initialized() {
    if !INITIALIZED.swap(true, Ordering::AcqRel) {
        let mut n = crate::sys::lock(&NOTIFY);
        n.queue.push_back((XNOTIFY_SYS_SIGNINCHANGED, 1));
        n.queue.push_back((XNOTIFY_LIVE_CONNECTIONCHANGED, 0));
    }
}

pub fn push_notification(id: u32, param: u32) {
    let mut n = crate::sys::lock(&NOTIFY);
    if n.queue.len() < 256 {
        n.queue.push_back((id, param));
    }
}

pub fn create_listener(areas: u64) -> usize {
    mark_initialized();
    let h = alloc_handle();
    crate::sys::lock(&NOTIFY).listeners.insert(h, areas);
    h
}

pub fn pop_notification(handle: usize, filter: u32) -> Option<(u32, u32)> {
    let mut n = crate::sys::lock(&NOTIFY);
    if !n.listeners.contains_key(&handle) {
        return None;
    }
    if filter == 0 {
        return n.queue.pop_front();
    }
    let pos = n.queue.iter().position(|&(id, _)| id == filter)?;
    n.queue.remove(pos)
}

// --- XOVERLAPPED ------------------------------------------------------------------------

/// 32-bit `XOVERLAPPED` is 28 bytes (7 `u32`s):
///   +0: InternalLow, +4: InternalHigh, +8: InternalContext, +12: hEvent,
///   +16: pCompletionRoutine, +20: dwCompletionContext, +24: dwExtendedError.
pub unsafe fn complete_overlapped(overlapped: *mut c_void, status: u32, count: u32) -> u32 {
    if overlapped.is_null() {
        return status;
    }
    unsafe {
        let words = overlapped.cast::<u32>();
        words.add(0).write_unaligned(status); // InternalLow
        words.add(1).write_unaligned(count);  // InternalHigh
        words.add(2).write_unaligned(0);      // InternalContext
        let event = words.add(3).read_unaligned() as usize as HANDLE;
        words.add(6).write_unaligned(status); // dwExtendedError
        if !event.is_null() {
            SetEvent(event);
        }
    }
    ERROR_IO_PENDING
}

pub unsafe fn overlapped_result(overlapped: *mut c_void, result: *mut u32) -> u32 {
    if overlapped.is_null() {
        return ERROR_INVALID_PARAMETER;
    }
    unsafe {
        let words = overlapped.cast::<u32>();
        let status = words.add(0).read_unaligned();
        let count = words.add(1).read_unaligned();
        if !result.is_null() {
            result.write_unaligned(count);
        }
        status
    }
}

pub unsafe fn overlapped_extended_error(overlapped: *mut c_void) -> u32 {
    if overlapped.is_null() {
        return ERROR_INVALID_PARAMETER;
    }
    unsafe { overlapped.cast::<u32>().add(6).read_unaligned() }
}

// --- Enumerators & Sessions -------------------------------------------------------------

#[derive(Clone)]
pub enum EnumKind {
    Friends { items: Vec<(u64, String)>, pos: usize },
    Empty,
}

static ENUMS: LazyLock<Mutex<HashMap<usize, EnumKind>>> = LazyLock::new(Mutex::default);

pub fn create_empty_enum(buf_size: *mut u32, out_handle: *mut usize) -> u32 {
    if !buf_size.is_null() {
        unsafe { buf_size.write_unaligned(64) };
    }
    let h = alloc_handle();
    crate::sys::lock(&ENUMS).insert(h, EnumKind::Empty);
    if !out_handle.is_null() {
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
        unsafe { buf_size.write_unaligned(needed) };
    }
    let h = alloc_handle();
    crate::sys::lock(&ENUMS).insert(h, EnumKind::Friends { items, pos: 0 });
    if !out_handle.is_null() {
        unsafe { out_handle.write_unaligned(h) };
    }
    ERROR_SUCCESS
}

pub unsafe fn enumerate(
    handle: usize,
    buf: *mut u8,
    buf_len: u32,
    count_out: *mut u32,
    overlapped: *mut c_void,
) -> u32 {
    let mut enums = crate::sys::lock(&ENUMS);
    let Some(kind) = enums.get_mut(&handle) else {
        if !count_out.is_null() {
            unsafe { count_out.write_unaligned(0) };
        }
        return unsafe { complete_overlapped(overlapped, ERROR_NO_MORE_FILES, 0) };
    };
    let written = match kind {
        EnumKind::Empty => 0u32,
        EnumKind::Friends { items, pos } => {
            const ENTRY_SIZE: usize = 200;
            let cap = (buf_len as usize) / ENTRY_SIZE;
            let mut n = 0usize;
            if !buf.is_null() && cap > 0 {
                while *pos < items.len() && n < cap {
                    let (xuid, name) = &items[*pos];
                    let dst = unsafe { buf.add(n * ENTRY_SIZE) };
                    unsafe {
                        std::ptr::write_bytes(dst, 0, ENTRY_SIZE);
                        dst.cast::<u64>().write_unaligned(*xuid);
                        let bytes = name.as_bytes();
                        let copy_len = bytes.len().min(15);
                        std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst.add(8), copy_len);
                        dst.add(24).cast::<u32>().write_unaligned(0x0000_0001 | 0x0000_0002);
                    }
                    *pos += 1;
                    n += 1;
                }
            }
            n as u32
        }
    };
    if !count_out.is_null() {
        unsafe { count_out.write_unaligned(written) };
    }
    let status = if written == 0 { ERROR_NO_MORE_FILES } else { ERROR_SUCCESS };
    unsafe { complete_overlapped(overlapped, status, written) }
}

// --- Sessions (backed by PeerParty LAN lobbies) -----------------------------------------

#[derive(Clone)]
pub struct SessionState {
    pub lobby_id: Option<String>,
}

static SESSIONS: LazyLock<Mutex<HashMap<usize, SessionState>>> = LazyLock::new(Mutex::default);

pub unsafe fn session_create(
    flags: u32,
    max_public: u32,
    max_private: u32,
    nonce_out: *mut u64,
    info: *mut c_void,
    overlapped: *mut c_void,
    out_handle: *mut usize,
) -> u32 {
    let mut session_id = local_xuid() ^ ((NEXT_HANDLE.load(Ordering::Relaxed) as u64) << 32);
    if !info.is_null() {
        let bytes = session_id.to_le_bytes();
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), info.cast::<u8>(), 8) };
        fill_title_xnaddr(unsafe { info.cast::<u8>().add(8) });
    } else {
        session_id = local_xuid();
    }
    if !nonce_out.is_null() {
        unsafe { nonce_out.write_unaligned(session_id) };
    }
    let mut lobby_id = None;
    let is_host = flags & 0x01 != 0;
    if is_host {
        if let Some(lan) = net::lan() {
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
                log!("gfwl: XSessionCreate host lobby={} sid={session_id:016x}", created.id);
                lobby_id = Some(created.id);
            }
        }
    }
    let h = alloc_handle();
    crate::sys::lock(&SESSIONS).insert(
        h,
        SessionState { lobby_id },
    );
    if !out_handle.is_null() {
        unsafe { out_handle.write_unaligned(h) };
    }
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
    let keep = |e: &Event| matches!(e, Event::SearchDone { .. });
    while Instant::now() < deadline {
        let mine = |e: &Event| matches!(e, Event::SearchDone { search, .. } if *search == id);
        if let Some(Event::SearchDone { results, .. }) = net::take_one(net::Front::Gfwl, mine, keep) {
            return results;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    lan.my_lobbies("gfwl.session")
}

pub unsafe fn session_search(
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
    let Some(max_needed) = capped.checked_mul(SEARCH_RESULT_SIZE).and_then(|n| n.checked_add(8)) else {
        return ERROR_INVALID_PARAMETER;
    };
    let provided = unsafe { cb_buf.read_unaligned() } as usize;
    // Two-call size probe: answer from `max_results` immediately without blocking on a
    // LAN search (avoids double-blocking and TOCTOU size mismatches).
    if results.is_null() {
        unsafe { cb_buf.write_unaligned(max_needed as u32) };
        return ERROR_INSUFFICIENT_BUFFER;
    }
    let lobbies = if capped == 0 { Vec::new() } else { search_lan_sessions(capped as u32) };
    let count = lobbies.len().min(capped);
    let Some(needed) = count.checked_mul(SEARCH_RESULT_SIZE).and_then(|n| n.checked_add(8)) else {
        return ERROR_INVALID_PARAMETER;
    };
    unsafe { cb_buf.write_unaligned(needed as u32) };
    if provided < needed {
        return ERROR_INSUFFICIENT_BUFFER;
    }
    unsafe {
        let base = results.cast::<u8>();
        std::ptr::write_bytes(base, 0, needed);
        let hdr = base.cast::<u32>();
        hdr.add(0).write_unaligned(count as u32);
        hdr.add(1).write_unaligned(if count > 0 { base.add(8) as usize as u32 } else { 0 });
        for (idx, lobby) in lobbies.iter().take(count).enumerate() {
            let entry = base.add(8 + idx * SEARCH_RESULT_SIZE);
            let sid = lobby
                .attr("gfwl_sid")
                .and_then(|a| u64::from_str_radix(a.value.text().trim(), 16).ok())
                .unwrap_or_else(|| peer_xuid(lobby.owner));
            let ip = net::lan()
                .and_then(|l| l.peer_direct_ip(lobby.owner).or_else(|| l.peer_ip(lobby.owner)))
                .and_then(|ip| match ip {
                    IpAddr::V4(v4) => Some(v4),
                    IpAddr::V6(_) => None,
                })
                .unwrap_or(Ipv4Addr::LOCALHOST);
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
    unsafe { complete_overlapped(overlapped, ERROR_SUCCESS, count as u32) }
}

pub fn close_handle(h: usize) -> i32 {
    if h == 0 || h == INVALID_HANDLE_VALUE {
        return 0;
    }
    crate::sys::lock(&NOTIFY).listeners.remove(&h);
    crate::sys::lock(&ENUMS).remove(&h);
    let removed = crate::sys::lock(&SESSIONS).remove(&h);
    if let Some(s) = removed {
        if let (Some(lid), Some(lan)) = (s.lobby_id, net::lan()) {
            let _ = lan.leave(&lid);
        }
    }
    1
}

// --- Protected Buffers ------------------------------------------------------------------

static PBUFFERS: LazyLock<Mutex<HashMap<usize, Vec<u8>>>> = LazyLock::new(Mutex::default);

pub unsafe fn pbuffer_alloc(size: u32, out_ptr: *mut *mut u8) -> u32 {
    if out_ptr.is_null() {
        return E_INVALIDARG;
    }
    let Some(total) = (size as usize).checked_add(4) else {
        return E_INVALIDARG;
    };
    let mut buf = vec![0u8; total];
    buf[..4].copy_from_slice(&size.to_le_bytes());
    let ptr = buf.as_mut_ptr();
    let key = ptr as usize;
    crate::sys::lock(&PBUFFERS).insert(key, buf);
    unsafe { out_ptr.write_unaligned(ptr) };
    ERROR_SUCCESS
}

pub fn pbuffer_free(ptr: *mut u8) -> u32 {
    if !ptr.is_null() {
        crate::sys::lock(&PBUFFERS).remove(&(ptr as usize));
    }
    ERROR_SUCCESS
}

pub unsafe fn pbuffer_get_bytes(ptr: *mut u8, offset: u32, dst: *mut u8, size: u32) -> u32 {
    let map = crate::sys::lock(&PBUFFERS);
    let Some(buf) = map.get(&(ptr as usize)) else {
        return E_INVALIDARG;
    };
    let Some(start) = (offset as usize).checked_add(4) else {
        return E_INVALIDARG;
    };
    let Some(end) = start.checked_add(size as usize) else {
        return E_INVALIDARG;
    };
    if end > buf.len() || dst.is_null() {
        return E_INVALIDARG;
    }
    unsafe { std::ptr::copy_nonoverlapping(buf[start..end].as_ptr(), dst, size as usize) };
    ERROR_SUCCESS
}

// --- XNet -------------------------------------------------------------------------------

pub const WSAEINVAL: i32 = 10022;

static XNET_ADDRS: LazyLock<Mutex<HashMap<u32, ([u8; 36], [u8; 8])>>> = LazyLock::new(Mutex::default);

/// XNADDR is 36 bytes:
///   +0: ina (4), +4: inaOnline (4), +8: wPortOnline (2, big-endian),
///   +10: abEnet (6), +16: abOnline (20)
pub fn fill_xnaddr(dst: *mut u8, ip: Ipv4Addr, id: u64) -> u32 {
    if dst.is_null() {
        return 0;
    }
    let octets = ip.octets();
    unsafe {
        std::ptr::write_bytes(dst, 0, 36);
        std::ptr::copy_nonoverlapping(octets.as_ptr(), dst, 4);
        std::ptr::copy_nonoverlapping(octets.as_ptr(), dst.add(4), 4);
        dst.add(8).cast::<u16>().write_unaligned(3074u16.to_be());
        let id_bytes = id.to_le_bytes();
        std::ptr::copy_nonoverlapping(id_bytes.as_ptr(), dst.add(10), 6);
        std::ptr::copy_nonoverlapping(id_bytes.as_ptr(), dst.add(16), 8);
    }
    0x0001 | 0x0008
}

pub fn fill_title_xnaddr(dst: *mut u8) -> u32 {
    fill_xnaddr(dst, Ipv4Addr::LOCALHOST, local_xuid())
}

pub unsafe fn register_xnaddr(pxna: *const u8, pxnkid: *const u8, pina: *mut u32) -> i32 {
    if pxna.is_null() || pina.is_null() {
        return WSAEINVAL;
    }
    let mut raw = [0u8; 36];
    unsafe { std::ptr::copy_nonoverlapping(pxna, raw.as_mut_ptr(), 36) };
    let mut xnkid = [0u8; 8];
    if !pxnkid.is_null() {
        unsafe { std::ptr::copy_nonoverlapping(pxnkid, xnkid.as_mut_ptr(), 8) };
    }
    let ina_local = u32::from_ne_bytes([raw[0], raw[1], raw[2], raw[3]]);
    let ina_online = u32::from_ne_bytes([raw[4], raw[5], raw[6], raw[7]]);
    let ina = if ina_local != 0 {
        ina_local
    } else if ina_online != 0 {
        ina_online
    } else {
        u32::from_ne_bytes(Ipv4Addr::LOCALHOST.octets())
    };
    {
        let mut map = crate::sys::lock(&XNET_ADDRS);
        if map.len() < 1024 || map.contains_key(&ina) {
            map.insert(ina, (raw, xnkid));
        }
    }
    unsafe { pina.write_unaligned(ina) };
    0
}

pub unsafe fn lookup_xnaddr(ina: u32, pxna: *mut u8, pxnkid: *mut u8) -> i32 {
    let Some((raw, xnkid)) = crate::sys::lock(&XNET_ADDRS).get(&ina).copied() else {
        return WSAEINVAL;
    };
    if !pxna.is_null() {
        unsafe { std::ptr::copy_nonoverlapping(raw.as_ptr(), pxna, 36) };
    }
    if !pxnkid.is_null() {
        unsafe { std::ptr::copy_nonoverlapping(xnkid.as_ptr(), pxnkid, 8) };
    }
    0
}

pub fn unregister_inaddr(ina: u32) -> i32 {
    crate::sys::lock(&XNET_ADDRS).remove(&ina);
    0
}
