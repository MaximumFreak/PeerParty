//! Shared state for the Games for Windows Live (`xlive.dll`) stand-in: local
//! identity, notification queue, overlapped completion, enumerators, XNet/LAN session
//! mapping, and protected buffers.

use peerparty_core::sync::traced;
use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use peerparty_core::{Attr, Event, Lobby, PeerId, Permission, Query, Value};
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Security::Cryptography::BCryptGenRandom;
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

pub const XNOTIFY_SYS_UI: u32 = 0x0000_0009;
pub const XNOTIFY_SYS_SIGNINCHANGED: u32 = 0x0000_000A;
pub const XNOTIFY_LIVE_CONNECTIONCHANGED: u32 = 0x0200_0001;
pub const XNOTIFY_LIVE_INVITE_ACCEPTED: u32 = 0x0200_0002;

pub const XUSER_SIGNIN_STATE_SIGNED_IN_TO_LIVE: u32 = 2;
pub const XNET_CONNECT_STATUS_CONNECTED: u32 = 2;
pub const XONLINE_NAT_OPEN: u32 = 1;
pub const XNET_GET_XNADDR_ETHERNET: u32 = 0x0002;
pub const XNET_GET_XNADDR_STATIC: u32 = 0x0004;
pub const XNET_GET_XNADDR_ONLINE: u32 = 0x0080;

pub const XNET_XNKID_MASK: u8 = 0xF0;
pub const XNET_XNKID_SYSTEM_LINK_XPLAT: u8 = 0x40;
pub const XNET_XNKID_ONLINE_PEER: u8 = 0x80;

static INITIALIZED: AtomicBool = AtomicBool::new(false);
static NEXT_HANDLE: AtomicU32 = AtomicU32::new(0x4746_0001);
static SYSTEM_LINK_PORT: AtomicU16 = AtomicU16::new(3074);

pub fn get_system_link_port() -> u16 {
    SYSTEM_LINK_PORT.load(Ordering::Relaxed)
}

pub fn set_system_link_port(port: u16) -> i32 {
    if port == 0 {
        return WSAEINVAL;
    }
    SYSTEM_LINK_PORT.store(port, Ordering::Relaxed);
    0
}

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

struct NotifyListener {
    areas: u64,
    queue: VecDeque<(u32, u32)>,
}

struct NotifyState {
    listeners: HashMap<usize, NotifyListener>,
    retained: VecDeque<(u32, u32)>,
}

#[cfg(test)]
pub(super) static NOTIFY_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

static NOTIFY: LazyLock<traced::Mutex<NotifyState>> = LazyLock::new(|| {
    traced::Mutex::new(
        "gfwl.state.notify",
        NotifyState {
            listeners: HashMap::new(),
            retained: VecDeque::new(),
        },
    )
});

/// GFWL `XNID_AREA(msgid)` encodes the notification area bit index in bits 25..30.
fn area_matches(areas: u64, id: u32) -> bool {
    if id == 0 {
        return false;
    }
    let area = (id >> 25) & 0x3F;
    areas == 0 || (areas & (1u64 << area)) != 0
}

fn push_notification_locked(n: &mut NotifyState, id: u32, param: u32) {
    let mut delivered = false;
    for listener in n.listeners.values_mut() {
        if area_matches(listener.areas, id) {
            if listener.queue.len() < 256 {
                listener.queue.push_back((id, param));
            }
            delivered = true;
        }
    }
    if !delivered && n.retained.len() < 256 {
        n.retained.push_back((id, param));
    }
}

pub fn mark_initialized() {
    if !INITIALIZED.swap(true, Ordering::AcqRel) {
        let mut n = super::lock_sdk(&NOTIFY, "gfwl.state.notify");
        push_notification_locked(&mut n, XNOTIFY_SYS_SIGNINCHANGED, 1);
        push_notification_locked(&mut n, XNOTIFY_LIVE_CONNECTIONCHANGED, 0);
    }
}

pub fn push_notification(id: u32, param: u32) {
    let mut n = super::lock_sdk(&NOTIFY, "gfwl.state.notify");
    push_notification_locked(&mut n, id, param);
}

pub fn create_listener(areas: u64) -> usize {
    mark_initialized();
    let h = alloc_handle();
    let mut n = super::lock_sdk(&NOTIFY, "gfwl.state.notify");
    let mut queue = VecDeque::new();
    let mut remaining = VecDeque::with_capacity(n.retained.len());
    while let Some((id, param)) = n.retained.pop_front() {
        if area_matches(areas, id) {
            queue.push_back((id, param));
        } else {
            remaining.push_back((id, param));
        }
    }
    n.retained = remaining;
    n.listeners.insert(h, NotifyListener { areas, queue });
    h
}

pub fn pop_notification(handle: usize, filter: u32) -> Option<(u32, u32)> {
    poll_lan_events();
    let mut n = super::lock_sdk(&NOTIFY, "gfwl.state.notify");
    let listener = n.listeners.get_mut(&handle)?;
    let pos = if filter == 0 {
        if listener.queue.is_empty() {
            return None;
        }
        0
    } else {
        if !area_matches(listener.areas, filter) {
            return None;
        }
        listener.queue.iter().position(|(id, _)| *id == filter)?
    };
    listener.queue.remove(pos)
}

// --- Invites & LAN event pump -----------------------------------------------------------

#[derive(Clone)]
pub struct AcceptedInvite {
    pub inviter_xuid: u64,
    pub session_id: u64,
    pub host_ip: Ipv4Addr,
}

static ACCEPTED_INVITE: LazyLock<traced::Mutex<Option<AcceptedInvite>>> =
    LazyLock::new(|| traced::Mutex::new("gfwl.state.accepted_invite", Default::default()));

/// Resolves the IPv4 address a GFWL peer should be reached at, preferring its virtual
/// LAN address when split-screen/multi-instance isolation is active so same-PC slots
/// don't collide on `127.0.0.1` in `XNET_ADDRS`.
fn peer_v4(peer: PeerId) -> Ipv4Addr {
    if crate::net::vlan::active()
        && let Some(vip) = crate::net::vlan::vlan_ip_for_peer(peer)
    {
        return vip;
    }
    net::lan()
        .and_then(|l| l.peer_direct_ip(peer).or_else(|| l.peer_ip(peer)))
        .and_then(|ip| match ip {
            IpAddr::V4(v4) => Some(v4),
            IpAddr::V6(_) => None,
        })
        .unwrap_or(Ipv4Addr::LOCALHOST)
}

pub fn poll_lan_events() {
    let Some(_lan) = net::lan() else {
        return;
    };
    net::subscribe(net::Front::Gfwl);
    let keep = |e: &Event| matches!(e, Event::SearchDone { .. });
    while let Some(Event::Invite { from, connect, .. }) = net::take_one(
        net::Front::Gfwl,
        |e| matches!(e, Event::Invite { .. }),
        |e| keep(e) || matches!(e, Event::Invite { .. }),
    ) {
        let host_ip = peer_v4(from);
        let session_id =
            u64::from_str_radix(connect.trim(), 16).unwrap_or_else(|_| peer_xuid(from));
        *super::lock_sdk(&ACCEPTED_INVITE, "gfwl.state.accepted_invite") = Some(AcceptedInvite {
            inviter_xuid: peer_xuid(from),
            session_id,
            host_ip,
        });
        push_notification(XNOTIFY_LIVE_INVITE_ACCEPTED, 0);
        log!("gfwl: invite received from peer sid={session_id:016x}");
    }
}

pub fn invite_send(recipients: &[u64]) -> u32 {
    let Some(lan) = net::lan() else {
        return ERROR_SUCCESS;
    };
    let lobby_id = super::lock_sdk(&SESSIONS, "gfwl.state.sessions")
        .values()
        .find_map(|s| s.lobby_id.clone());
    let Some(lobby_id) = lobby_id else {
        return ERROR_SUCCESS;
    };
    let lobby = lan.lobby(&lobby_id);
    let connect = lobby
        .as_ref()
        .and_then(|l| l.attr("gfwl_sid").map(|a| a.value.text()))
        .unwrap_or_else(|| format!("{:016x}", local_xuid()));
    let peers = lan.peers();
    for &xuid in recipients.iter().take(32) {
        if let Some((pid, _)) = peers.iter().find(|(id, _)| peer_xuid(*id) == xuid) {
            let _ = lan.invite(Some(*pid), &connect, lobby.as_ref());
        }
    }
    ERROR_SUCCESS
}

pub unsafe fn invite_get_accepted_info(out_info: *mut u8) -> u32 {
    poll_lan_events();
    if out_info.is_null() {
        return ERROR_INVALID_PARAMETER;
    }
    let Some(inv) = super::lock_sdk(&ACCEPTED_INVITE, "gfwl.state.accepted_invite").clone() else {
        return ERROR_FILE_NOT_FOUND;
    };
    // 32-bit packed XINVITE_INFO (84 bytes):
    //   +0: xuidInvitee (8), +8: xuidInviter (8), +16: dwTitleID (4),
    //   +20: hostInfo (60), +80: fFromGameInvite (4)
    unsafe {
        std::ptr::write_bytes(out_info, 0, 84);
        out_info.cast::<u64>().write_unaligned(local_xuid());
        out_info
            .add(8)
            .cast::<u64>()
            .write_unaligned(inv.inviter_xuid);
        std::ptr::copy_nonoverlapping(inv.session_id.to_le_bytes().as_ptr(), out_info.add(20), 8);
        fill_xnaddr(out_info.add(28), inv.host_ip, inv.inviter_xuid);
        out_info.add(80).cast::<u32>().write_unaligned(1);
    }
    ERROR_SUCCESS
}

// --- Per-user contexts & properties -----------------------------------------------------

static USER_CONTEXTS: LazyLock<traced::Mutex<HashMap<u32, u32>>> =
    LazyLock::new(|| traced::Mutex::new("gfwl.state.user_contexts", Default::default()));
static USER_PROPS: LazyLock<traced::Mutex<HashMap<u32, Vec<u8>>>> =
    LazyLock::new(|| traced::Mutex::new("gfwl.state.user_props", Default::default()));

pub fn set_user_context(ctx_id: u32, val: u32) {
    let mut map = super::lock_sdk(&USER_CONTEXTS, "gfwl.state.user_contexts");
    if map.len() < 256 || map.contains_key(&ctx_id) {
        map.insert(ctx_id, val);
    }
}

pub fn get_user_context(ctx_id: u32) -> Option<u32> {
    super::lock_sdk(&USER_CONTEXTS, "gfwl.state.user_contexts")
        .get(&ctx_id)
        .copied()
}

pub fn set_user_property(prop_id: u32, data: &[u8]) {
    if data.len() > 4096 {
        return;
    }
    let mut map = super::lock_sdk(&USER_PROPS, "gfwl.state.user_props");
    if map.len() < 256 || map.contains_key(&prop_id) {
        map.insert(prop_id, data.to_vec());
    }
}

pub fn get_user_property(prop_id: u32) -> Option<Vec<u8>> {
    super::lock_sdk(&USER_PROPS, "gfwl.state.user_props")
        .get(&prop_id)
        .cloned()
}

// --- XOVERLAPPED ------------------------------------------------------------------------

#[cfg(target_pointer_width = "32")]
crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn overlapped_completion_apc(param: usize) {
        if param == 0 {
            return;
        }
        let words = param as *const u32;
        let status = unsafe { words.add(0).read_unaligned() };
        let count = unsafe { words.add(1).read_unaligned() };
        let routine = unsafe { words.add(4).read_unaligned() } as usize;
        if routine != 0 {
            let f: unsafe extern "system" fn(u32, u32, *mut c_void) =
                unsafe { std::mem::transmute(routine) };
            unsafe { f(status, count, param as *mut c_void) };
        }
    }
}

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
        words.add(1).write_unaligned(count); // InternalHigh
        words.add(2).write_unaligned(0); // InternalContext
        let event = words.add(3).read_unaligned() as usize as HANDLE;
        words.add(6).write_unaligned(status); // dwExtendedError
        if !event.is_null() {
            SetEvent(event);
        }
        #[cfg(target_pointer_width = "32")]
        {
            let routine = words.add(4).read_unaligned() as usize;
            if routine != 0 {
                use windows_sys::Win32::System::Threading::{GetCurrentThread, QueueUserAPC};
                let _ = QueueUserAPC(
                    Some(overlapped_completion_apc),
                    GetCurrentThread(),
                    overlapped as usize,
                );
            }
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

static ENUMS: LazyLock<traced::Mutex<HashMap<usize, EnumKind>>> =
    LazyLock::new(|| traced::Mutex::new("gfwl.state.enums", Default::default()));

pub fn create_empty_enum(buf_size: *mut u32, out_handle: *mut usize) -> u32 {
    if !buf_size.is_null() {
        unsafe { buf_size.write_unaligned(64) };
    }
    let h = alloc_handle();
    super::lock_sdk(&ENUMS, "gfwl.state.enums").insert(h, EnumKind::Empty);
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
    super::lock_sdk(&ENUMS, "gfwl.state.enums").insert(h, EnumKind::Friends { items, pos: 0 });
    if !out_handle.is_null() {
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
        unsafe { buf_size.write_unaligned(needed) };
    }
    let h = alloc_handle();
    super::lock_sdk(&ENUMS, "gfwl.state.enums").insert(h, EnumKind::Presence { items, pos: 0 });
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
    let mut enums = super::lock_sdk(&ENUMS, "gfwl.state.enums");
    let Some(kind) = enums.get_mut(&handle) else {
        drop(enums);
        if !count_out.is_null() {
            unsafe { count_out.write_unaligned(0) };
        }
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
                        let dst = unsafe { buf.add(n * ENTRY_SIZE) };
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
                        let dst = unsafe { buf.add(n * ENTRY_SIZE) };
                        unsafe {
                            std::ptr::write_bytes(dst, 0, ENTRY_SIZE);
                            dst.cast::<u64>().write_unaligned(*xuid);
                            let bytes = name.as_bytes();
                            let copy_len = bytes.len().min(15);
                            std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst.add(8), copy_len);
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
        unsafe { count_out.write_unaligned(written) };
    }
    unsafe { complete_overlapped(overlapped, status, written) }
}

// --- Sessions (backed by PeerParty LAN lobbies) -----------------------------------------

#[derive(Clone)]
pub struct SessionState {
    pub lobby_id: Option<String>,
}

static SESSIONS: LazyLock<traced::Mutex<HashMap<usize, SessionState>>> =
    LazyLock::new(|| traced::Mutex::new("gfwl.state.sessions", Default::default()));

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
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), base, 8);
                fill_title_xnaddr(base.add(8));
                let _ = create_key(std::ptr::null_mut(), base.add(44));
            }
        }
        sid
    } else if !info.is_null() {
        // Non-host XSessionCreate receives the host's XSESSION_INFO as an input; never overwrite it.
        unsafe { info.cast::<u64>().read_unaligned() }
    } else {
        local_xuid()
    };
    if !nonce_out.is_null() {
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
    super::lock_sdk(&SESSIONS, "gfwl.state.sessions").insert(h, SessionState { lobby_id });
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
    let keep = |e: &Event| matches!(e, Event::SearchDone { .. } | Event::Invite { .. });
    while Instant::now() < deadline {
        let mine = |e: &Event| matches!(e, Event::SearchDone { search, .. } if *search == id);
        if let Some(Event::SearchDone { results, .. }) = net::take_one(net::Front::Gfwl, mine, keep)
        {
            return results;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    lan.my_lobbies("gfwl.session")
}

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
    let provided = unsafe { cb_buf.read_unaligned() } as usize;
    // Two-call size probe: answer from `max_results` immediately without blocking on a
    // LAN search (avoids double-blocking and TOCTOU size mismatches).
    if results.is_null() {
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
    unsafe { cb_buf.write_unaligned(needed as u32) };
    if provided < needed {
        return ERROR_INSUFFICIENT_BUFFER;
    }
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
    unsafe { complete_overlapped(overlapped, ERROR_SUCCESS, count as u32) }
}

pub unsafe fn session_search(
    max_results: u32,
    cb_buf: *mut u32,
    results: *mut c_void,
    overlapped: *mut c_void,
) -> u32 {
    unsafe { session_search_filtered(None, max_results, cb_buf, results, overlapped) }
}

pub unsafe fn session_delete(session: usize, overlapped: *mut c_void) -> u32 {
    let lobby_id = super::lock_sdk(&SESSIONS, "gfwl.state.sessions")
        .get_mut(&session)
        .and_then(|s| s.lobby_id.take());
    if let (Some(lid), Some(lan)) = (lobby_id, net::lan()) {
        let _ = lan.leave(&lid);
    }
    unsafe { complete_overlapped(overlapped, ERROR_SUCCESS, 0) }
}

pub fn close_handle(h: usize) -> i32 {
    if h == 0 || h == INVALID_HANDLE_VALUE {
        return 0;
    }
    super::lock_sdk(&NOTIFY, "gfwl.state.notify")
        .listeners
        .remove(&h);
    super::lock_sdk(&ENUMS, "gfwl.state.enums").remove(&h);
    let removed = super::lock_sdk(&SESSIONS, "gfwl.state.sessions").remove(&h);
    if let Some(s) = removed
        && let (Some(lid), Some(lan)) = (s.lobby_id, net::lan())
    {
        let _ = lan.leave(&lid);
    }
    1
}

// --- Protected Buffers ------------------------------------------------------------------

static PBUFFERS: LazyLock<traced::Mutex<HashMap<usize, Vec<u8>>>> =
    LazyLock::new(|| traced::Mutex::new("gfwl.state.pbuffers", Default::default()));

pub unsafe fn pbuffer_alloc(size: u32, out_ptr: *mut *mut u8) -> u32 {
    const MAX_PBUFFER_SIZE: u32 = 64 * 1024 * 1024;
    const MAX_PBUFFERS: usize = 4096;
    if out_ptr.is_null() || size > MAX_PBUFFER_SIZE {
        return E_INVALIDARG;
    }
    let Some(total) = (size as usize).checked_add(4) else {
        return E_INVALIDARG;
    };
    let mut map = super::lock_sdk(&PBUFFERS, "gfwl.state.pbuffers");
    if map.len() >= MAX_PBUFFERS {
        return E_INVALIDARG;
    }
    let mut buf = vec![0u8; total];
    buf[..4].copy_from_slice(&size.to_le_bytes());
    let ptr = buf.as_mut_ptr();
    let key = ptr as usize;
    map.insert(key, buf);
    drop(map);
    unsafe { out_ptr.write_unaligned(ptr) };
    ERROR_SUCCESS
}

pub fn pbuffer_free(ptr: *mut u8) -> u32 {
    if !ptr.is_null() {
        super::lock_sdk(&PBUFFERS, "gfwl.state.pbuffers").remove(&(ptr as usize));
    }
    ERROR_SUCCESS
}

pub unsafe fn pbuffer_get_bytes(ptr: *mut u8, offset: u32, dst: *mut u8, size: u32) -> u32 {
    let map = super::lock_sdk(&PBUFFERS, "gfwl.state.pbuffers");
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

pub unsafe fn pbuffer_set_bytes(ptr: *mut u8, offset: u32, src: *const u8, size: u32) -> u32 {
    let mut map = super::lock_sdk(&PBUFFERS, "gfwl.state.pbuffers");
    let Some(buf) = map.get_mut(&(ptr as usize)) else {
        return E_INVALIDARG;
    };
    let Some(start) = (offset as usize).checked_add(4) else {
        return E_INVALIDARG;
    };
    let Some(end) = start.checked_add(size as usize) else {
        return E_INVALIDARG;
    };
    if end > buf.len() || src.is_null() {
        return E_INVALIDARG;
    }
    unsafe { std::ptr::copy_nonoverlapping(src, buf[start..end].as_mut_ptr(), size as usize) };
    ERROR_SUCCESS
}

// --- XNet -------------------------------------------------------------------------------

pub const WSAEINVAL: i32 = 10022;

static XNET_ADDRS: LazyLock<traced::Mutex<HashMap<u32, ([u8; 36], [u8; 8])>>> =
    LazyLock::new(|| traced::Mutex::new("gfwl.state.xnet_addrs", Default::default()));
static XNET_QOS: LazyLock<traced::Mutex<HashMap<usize, Vec<u8>>>> =
    LazyLock::new(|| traced::Mutex::new("gfwl.state.xnet_qos", Default::default()));

/// XNADDR is 36 bytes:
///   +0: ina (4), +4: inaOnline (4), +8: wPortOnline (2, big-endian),
///   +10: abEnet (6), +16: abOnline (20)
pub fn fill_xnaddr(dst: *mut u8, ip: Ipv4Addr, id: u64) -> u32 {
    if dst.is_null() {
        return 0;
    }
    let octets = ip.octets();
    let port = get_system_link_port();
    unsafe {
        std::ptr::write_bytes(dst, 0, 36);
        std::ptr::copy_nonoverlapping(octets.as_ptr(), dst, 4);
        std::ptr::copy_nonoverlapping(octets.as_ptr(), dst.add(4), 4);
        dst.add(8).cast::<u16>().write_unaligned(port.to_be());
        let id_bytes = id.to_le_bytes();
        std::ptr::copy_nonoverlapping(id_bytes.as_ptr(), dst.add(10), 6);
        std::ptr::copy_nonoverlapping(id_bytes.as_ptr(), dst.add(16), 8);
    }
    XNET_GET_XNADDR_STATIC | XNET_GET_XNADDR_ETHERNET | XNET_GET_XNADDR_ONLINE
}

pub unsafe fn create_key(pxnkid: *mut u8, pxnkey: *mut u8) -> i32 {
    const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
    if !pxnkid.is_null() {
        let _ = unsafe {
            BCryptGenRandom(
                std::ptr::null_mut(),
                pxnkid,
                8,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        let first = unsafe { pxnkid.read() };
        unsafe { pxnkid.write((first & !XNET_XNKID_MASK) | XNET_XNKID_SYSTEM_LINK_XPLAT) };
    }
    if !pxnkey.is_null() {
        let _ = unsafe {
            BCryptGenRandom(
                std::ptr::null_mut(),
                pxnkey,
                16,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
    }
    0
}

/// Allocates a 32-bit `XNQOS` block reporting immediate low-latency connectivity for
/// `count` targets and signals `event` when non-null.
pub unsafe fn qos_lookup(count: u32, event: HANDLE, out_qos: *mut *mut c_void) -> i32 {
    if out_qos.is_null() {
        return WSAEINVAL;
    }
    let n = count.min(64) as usize;
    // XNQOS header: cxnqos (4), cxnqosPending (4), then n * XNQOSINFO (24 bytes each on x86).
    const INFO_SIZE: usize = 24;
    let total = 8 + n.max(1) * INFO_SIZE;
    let mut buf = vec![0u8; total];
    buf[0..4].copy_from_slice(&(n as u32).to_le_bytes());
    buf[4..8].copy_from_slice(&0u32.to_le_bytes()); // cxnqosPending = 0
    for i in 0..n {
        let o = 8 + i * INFO_SIZE;
        buf[o] = 0x01 | 0x02; // XNET_XNQOSINFO_COMPLETE | XNET_XNQOSINFO_TARGET_CONTACTED
        buf[o + 2..o + 4].copy_from_slice(&4u16.to_le_bytes()); // cProbesXmit
        buf[o + 4..o + 6].copy_from_slice(&4u16.to_le_bytes()); // cProbesRecv
        buf[o + 12..o + 14].copy_from_slice(&1u16.to_le_bytes()); // wRttMinInMsecs
        buf[o + 14..o + 16].copy_from_slice(&1u16.to_le_bytes()); // wRttMedInMsecs
        buf[o + 16..o + 20].copy_from_slice(&1_000_000u32.to_le_bytes()); // dwUpBitsPerSec
        buf[o + 20..o + 24].copy_from_slice(&1_000_000u32.to_le_bytes()); // dwDnBitsPerSec
    }
    let ptr = buf.as_mut_ptr().cast::<c_void>();
    {
        let mut map = super::lock_sdk(&XNET_QOS, "gfwl.state.xnet_qos");
        if map.len() >= 256 {
            return WSAEINVAL;
        }
        map.insert(ptr as usize, buf);
    }
    unsafe { out_qos.write_unaligned(ptr) };
    if !event.is_null() {
        unsafe { SetEvent(event) };
    }
    0
}

pub fn qos_release(qos: *mut c_void) -> i32 {
    if !qos.is_null() {
        super::lock_sdk(&XNET_QOS, "gfwl.state.xnet_qos").remove(&(qos as usize));
    }
    0
}

pub fn fill_title_xnaddr(dst: *mut u8) -> u32 {
    let ip = crate::net::vlan::own_virtual_ip().unwrap_or(Ipv4Addr::LOCALHOST);
    fill_xnaddr(dst, ip, local_xuid())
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
        let mut map = super::lock_sdk(&XNET_ADDRS, "gfwl.state.xnet_addrs");
        if map.len() < 1024 || map.contains_key(&ina) {
            map.insert(ina, (raw, xnkid));
        }
    }
    unsafe { pina.write_unaligned(ina) };
    0
}

pub unsafe fn lookup_xnaddr(ina: u32, pxna: *mut u8, pxnkid: *mut u8) -> i32 {
    let Some((raw, xnkid)) = super::lock_sdk(&XNET_ADDRS, "gfwl.state.xnet_addrs")
        .get(&ina)
        .copied()
    else {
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
    super::lock_sdk(&XNET_ADDRS, "gfwl.state.xnet_addrs").remove(&ina);
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_xuid_is_deterministic_and_preserves_high_prefix() {
        let a = PeerId([0x11; 16]);
        let b = PeerId([0x22; 16]);
        let xa = peer_xuid(a);
        let xb = peer_xuid(b);
        assert_eq!(xa, peer_xuid(a));
        assert_ne!(xa, xb);
        assert_eq!(xa >> 32, 0x0009_0000);
        assert_eq!(xb >> 32, 0x0009_0000);
        assert_eq!(local_xuid() >> 32, 0x0009_0000);
    }

    #[test]
    fn user_context_and_property_round_trip_and_reject_oversized() {
        let ctx_id = 0x7100_0001;
        set_user_context(ctx_id, 42);
        assert_eq!(get_user_context(ctx_id), Some(42));
        set_user_context(ctx_id, 99);
        assert_eq!(get_user_context(ctx_id), Some(99));

        let prop_id = 0x7100_0002;
        set_user_property(prop_id, b"hello");
        assert_eq!(get_user_property(prop_id).as_deref(), Some(&b"hello"[..]));
        // Oversized (>4096) properties are ignored.
        let oversized_id = 0x7100_0003;
        set_user_property(oversized_id, &vec![0xAB; 4097]);
        assert_eq!(get_user_property(oversized_id), None);
    }

    #[test]
    fn overlapped_complete_result_and_extended_error() {
        assert_eq!(
            unsafe { complete_overlapped(std::ptr::null_mut(), ERROR_SUCCESS, 5) },
            ERROR_SUCCESS
        );
        assert_eq!(
            unsafe { overlapped_result(std::ptr::null_mut(), std::ptr::null_mut()) },
            ERROR_INVALID_PARAMETER
        );
        assert_eq!(
            unsafe { overlapped_extended_error(std::ptr::null_mut()) },
            ERROR_INVALID_PARAMETER
        );

        let mut ov = [0u32; 7];
        let ptr = ov.as_mut_ptr().cast::<c_void>();
        assert_eq!(
            unsafe { complete_overlapped(ptr, ERROR_SUCCESS, 12) },
            ERROR_IO_PENDING
        );
        let mut count = 0u32;
        assert_eq!(unsafe { overlapped_result(ptr, &mut count) }, ERROR_SUCCESS);
        assert_eq!(count, 12);
        assert_eq!(unsafe { overlapped_extended_error(ptr) }, ERROR_SUCCESS);
    }

    #[test]
    fn empty_enum_and_unknown_handle_return_no_more_files() {
        assert_eq!(close_handle(0), 0);
        assert_eq!(close_handle(INVALID_HANDLE_VALUE), 0);

        let mut cb = 0u32;
        let mut h = 0usize;
        assert_eq!(create_empty_enum(&mut cb, &mut h), ERROR_SUCCESS);
        assert_eq!(cb, 64);
        assert_ne!(h, 0);

        let mut buf = [0u8; 64];
        let mut got = 99u32;
        assert_eq!(
            unsafe {
                enumerate(
                    h,
                    buf.as_mut_ptr(),
                    buf.len() as u32,
                    &mut got,
                    std::ptr::null_mut(),
                )
            },
            ERROR_NO_MORE_FILES
        );
        assert_eq!(got, 0);
        assert_eq!(close_handle(h), 1);

        // Closed/unknown handle also returns ERROR_NO_MORE_FILES.
        got = 77;
        assert_eq!(
            unsafe {
                enumerate(
                    h,
                    buf.as_mut_ptr(),
                    buf.len() as u32,
                    &mut got,
                    std::ptr::null_mut(),
                )
            },
            ERROR_NO_MORE_FILES
        );
        assert_eq!(got, 0);
    }

    #[test]
    fn presence_enum_paginates_and_exhausts_cleanly() {
        let xuids = [
            0x0009_0000_0000_0101u64,
            0x0009_0000_0000_0102u64,
            0x0009_0000_0000_0103u64,
        ];
        let mut cb = 0u32;
        let mut h = 0usize;
        assert_eq!(create_presence_enum(&xuids, &mut cb, &mut h), ERROR_SUCCESS);
        assert_eq!(cb, 3 * 160);

        let mut page = vec![0u8; 2 * 160];
        let mut got = 0u32;
        assert_eq!(
            unsafe {
                enumerate(
                    h,
                    page.as_mut_ptr(),
                    page.len() as u32,
                    &mut got,
                    std::ptr::null_mut(),
                )
            },
            ERROR_SUCCESS
        );
        assert_eq!(got, 2);
        assert_eq!(u64::from_le_bytes(page[0..8].try_into().unwrap()), xuids[0]);
        assert_eq!(
            u64::from_le_bytes(page[160..168].try_into().unwrap()),
            xuids[1]
        );

        assert_eq!(
            unsafe {
                enumerate(
                    h,
                    page.as_mut_ptr(),
                    page.len() as u32,
                    &mut got,
                    std::ptr::null_mut(),
                )
            },
            ERROR_SUCCESS
        );
        assert_eq!(got, 1);
        assert_eq!(u64::from_le_bytes(page[0..8].try_into().unwrap()), xuids[2]);

        assert_eq!(
            unsafe {
                enumerate(
                    h,
                    page.as_mut_ptr(),
                    page.len() as u32,
                    &mut got,
                    std::ptr::null_mut(),
                )
            },
            ERROR_NO_MORE_FILES
        );
        assert_eq!(got, 0);
        assert_eq!(close_handle(h), 1);
    }

    #[test]
    fn pbuffer_alloc_read_write_bounds_and_free() {
        assert_eq!(
            unsafe { pbuffer_alloc(16, std::ptr::null_mut()) },
            E_INVALIDARG
        );
        assert_eq!(pbuffer_free(std::ptr::null_mut()), ERROR_SUCCESS);

        let mut ptr: *mut u8 = std::ptr::null_mut();
        assert_eq!(unsafe { pbuffer_alloc(16, &mut ptr) }, ERROR_SUCCESS);
        assert!(!ptr.is_null());

        let payload = b"PeerParty!";
        assert_eq!(
            unsafe { pbuffer_set_bytes(ptr, 2, payload.as_ptr(), payload.len() as u32) },
            ERROR_SUCCESS
        );
        let mut out = [0u8; 10];
        assert_eq!(
            unsafe { pbuffer_get_bytes(ptr, 2, out.as_mut_ptr(), out.len() as u32) },
            ERROR_SUCCESS
        );
        assert_eq!(&out, payload);

        // Bounds, integer overflow, and null pointer checks.
        assert_eq!(
            unsafe { pbuffer_get_bytes(ptr, 10, out.as_mut_ptr(), 10) },
            E_INVALIDARG
        );
        assert_eq!(
            unsafe { pbuffer_set_bytes(ptr, u32::MAX, payload.as_ptr(), 4) },
            E_INVALIDARG
        );
        assert_eq!(
            unsafe { pbuffer_get_bytes(ptr, 0, std::ptr::null_mut(), 4) },
            E_INVALIDARG
        );
        assert_eq!(
            unsafe { pbuffer_set_bytes(ptr, 0, std::ptr::null(), 4) },
            E_INVALIDARG
        );

        assert_eq!(pbuffer_free(ptr), ERROR_SUCCESS);
        assert_eq!(
            unsafe { pbuffer_get_bytes(ptr, 0, out.as_mut_ptr(), 4) },
            E_INVALIDARG
        );
    }

    #[test]
    fn fill_xnaddr_and_create_key_populate_wire_layout() {
        assert_eq!(fill_xnaddr(std::ptr::null_mut(), Ipv4Addr::LOCALHOST, 1), 0);

        let mut xn = [0u8; 36];
        let ip = Ipv4Addr::new(10, 20, 30, 40);
        let id = 0x0102_0304_0506_0708u64;
        assert_eq!(
            fill_xnaddr(xn.as_mut_ptr(), ip, id),
            XNET_GET_XNADDR_STATIC | XNET_GET_XNADDR_ETHERNET | XNET_GET_XNADDR_ONLINE
        );
        assert_eq!(&xn[0..4], &[10, 20, 30, 40]);
        assert_eq!(&xn[4..8], &[10, 20, 30, 40]);
        assert_eq!(u16::from_be_bytes([xn[8], xn[9]]), get_system_link_port());
        assert_eq!(&xn[10..16], &id.to_le_bytes()[..6]);
        assert_eq!(&xn[16..24], &id.to_le_bytes());

        let mut kid = [0u8; 8];
        let mut key = [0u8; 16];
        assert_eq!(unsafe { create_key(kid.as_mut_ptr(), key.as_mut_ptr()) }, 0);
        assert_eq!(kid[0] & XNET_XNKID_MASK, XNET_XNKID_SYSTEM_LINK_XPLAT);
        assert_eq!(
            unsafe { create_key(std::ptr::null_mut(), std::ptr::null_mut()) },
            0
        );
    }

    #[test]
    fn xnet_register_lookup_fallback_and_unregister() {
        assert_eq!(
            unsafe { register_xnaddr(std::ptr::null(), std::ptr::null(), std::ptr::null_mut()) },
            WSAEINVAL
        );

        let mut xn = [0u8; 36];
        xn[0..4].copy_from_slice(&[10, 99, 1, 2]);
        xn[4..8].copy_from_slice(&[10, 99, 1, 3]);
        let kid = [1u8, 2, 3, 4, 5, 6, 7, 8];
        let mut ina = 0u32;
        assert_eq!(
            unsafe { register_xnaddr(xn.as_ptr(), kid.as_ptr(), &mut ina) },
            0
        );
        assert_eq!(ina, u32::from_ne_bytes([10, 99, 1, 2]));

        let mut out_xn = [0u8; 36];
        let mut out_kid = [0u8; 8];
        assert_eq!(
            unsafe { lookup_xnaddr(ina, out_xn.as_mut_ptr(), out_kid.as_mut_ptr()) },
            0
        );
        assert_eq!(out_xn, xn);
        assert_eq!(out_kid, kid);
        assert_eq!(unregister_inaddr(ina), 0);
        assert_eq!(
            unsafe { lookup_xnaddr(ina, out_xn.as_mut_ptr(), out_kid.as_mut_ptr()) },
            WSAEINVAL
        );

        // Zero ina_local falls back to ina_online.
        let mut xn_online = [0u8; 36];
        xn_online[4..8].copy_from_slice(&[10, 99, 2, 3]);
        let mut ina2 = 0u32;
        assert_eq!(
            unsafe { register_xnaddr(xn_online.as_ptr(), std::ptr::null(), &mut ina2) },
            0
        );
        assert_eq!(ina2, u32::from_ne_bytes([10, 99, 2, 3]));
        assert_eq!(unregister_inaddr(ina2), 0);
    }

    #[test]
    fn qos_lookup_populates_entries_clamps_count_and_releases() {
        assert_eq!(
            unsafe { qos_lookup(1, std::ptr::null_mut(), std::ptr::null_mut()) },
            WSAEINVAL
        );
        assert_eq!(qos_release(std::ptr::null_mut()), 0);

        let mut qos: *mut c_void = std::ptr::null_mut();
        assert_eq!(unsafe { qos_lookup(3, std::ptr::null_mut(), &mut qos) }, 0);
        assert!(!qos.is_null());
        unsafe {
            let hdr = std::slice::from_raw_parts(qos.cast::<u8>(), 8 + 3 * 24);
            assert_eq!(u32::from_le_bytes(hdr[0..4].try_into().unwrap()), 3);
            assert_eq!(u32::from_le_bytes(hdr[4..8].try_into().unwrap()), 0);
            for i in 0..3 {
                let o = 8 + i * 24;
                assert_eq!(hdr[o], 0x03);
                assert_eq!(u16::from_le_bytes([hdr[o + 12], hdr[o + 13]]), 1);
            }
        }
        assert_eq!(qos_release(qos), 0);

        // Requests > 64 targets clamp cleanly to 64.
        let mut qos_big: *mut c_void = std::ptr::null_mut();
        assert_eq!(
            unsafe { qos_lookup(100, std::ptr::null_mut(), &mut qos_big) },
            0
        );
        unsafe {
            let count = std::ptr::read_unaligned(qos_big.cast::<u32>());
            assert_eq!(count, 64);
        }
        assert_eq!(qos_release(qos_big), 0);
    }

    #[test]
    fn notification_filter_matches_specific_id_and_preserves_others() {
        let _guard = NOTIFY_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let h = create_listener(0x02);
        while pop_notification(h, 0).is_some() {}

        push_notification(XNOTIFY_LIVE_CONNECTIONCHANGED, 10);
        push_notification(XNOTIFY_LIVE_INVITE_ACCEPTED, 20);

        // Filtering for invite accepted skips connection changed and leaves it queued.
        assert_eq!(
            pop_notification(h, XNOTIFY_LIVE_INVITE_ACCEPTED),
            Some((XNOTIFY_LIVE_INVITE_ACCEPTED, 20))
        );
        assert_eq!(
            pop_notification(h, 0),
            Some((XNOTIFY_LIVE_CONNECTIONCHANGED, 10))
        );
        assert_eq!(pop_notification(h, 0), None);
        assert_eq!(close_handle(h), 1);
    }

    #[test]
    fn notification_fanout_delivers_to_each_listener_independently() {
        let _guard = NOTIFY_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let h1 = create_listener(0x02);
        let h2 = create_listener(0x02);
        while pop_notification(h1, 0).is_some() {}
        while pop_notification(h2, 0).is_some() {}

        push_notification(XNOTIFY_LIVE_CONNECTIONCHANGED, 1);
        assert_eq!(
            pop_notification(h1, 0),
            Some((XNOTIFY_LIVE_CONNECTIONCHANGED, 1))
        );
        assert_eq!(
            pop_notification(h2, 0),
            Some((XNOTIFY_LIVE_CONNECTIONCHANGED, 1))
        );
        assert_eq!(pop_notification(h1, 0), None);
        assert_eq!(pop_notification(h2, 0), None);
        assert_eq!(close_handle(h1), 1);
        assert_eq!(close_handle(h2), 1);
    }

    #[test]
    fn invite_get_accepted_info_rejects_null_and_writes_84_bytes() {
        assert_eq!(
            unsafe { invite_get_accepted_info(std::ptr::null_mut()) },
            ERROR_INVALID_PARAMETER
        );
        let mut buf = [0xAAu8; 88];
        if crate::gfwl::lock_sdk(&ACCEPTED_INVITE, "gfwl.state.accepted_invite").is_none() {
            assert_eq!(
                unsafe { invite_get_accepted_info(buf.as_mut_ptr()) },
                ERROR_FILE_NOT_FOUND
            );
        }
        *crate::gfwl::lock_sdk(&ACCEPTED_INVITE, "gfwl.state.accepted_invite") =
            Some(AcceptedInvite {
                inviter_xuid: 0x0009_0000_0000_0042,
                host_ip: Ipv4Addr::new(10, 245, 1, 9),
                session_id: 0x8011_2233_4455_6677,
            });
        assert_eq!(
            unsafe { invite_get_accepted_info(buf.as_mut_ptr()) },
            ERROR_SUCCESS
        );
        // Packed XINVITE_INFO is 84 bytes; guard bytes 84..88 must remain untouched.
        assert_eq!(&buf[84..88], &[0xAA; 4]);
        *crate::gfwl::lock_sdk(&ACCEPTED_INVITE, "gfwl.state.accepted_invite") = None;
    }
}
