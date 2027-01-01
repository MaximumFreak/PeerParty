//! Shared state for the Games for Windows Live (`xlive.dll`) stand-in: local
//! identity, notification queue, overlapped completion, enumerators, XNet/LAN session
//! mapping, and protected buffers.

mod enum_session;
mod xnet;

pub use enum_session::{
    create_empty_enum, create_friends_enum, create_presence_enum, enumerate, session_create,
    session_delete, session_search, session_search_filtered,
};
pub use xnet::{
    WSAEINVAL, create_key, fill_title_xnaddr, fill_xnaddr, lookup_xnaddr, pbuffer_alloc,
    pbuffer_free, pbuffer_get_bytes, pbuffer_set_bytes, qos_lookup, qos_release, register_xnaddr,
    unregister_inaddr,
};

use peerparty_core::sync::traced;
use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, Ordering};

use peerparty_core::{Event, PeerId};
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
pub(super) static NEXT_HANDLE: AtomicU32 = AtomicU32::new(0x4746_0001);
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

pub(super) fn alloc_handle() -> usize {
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

#[cfg(test)]
pub(super) static USER_STATE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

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

const MAX_NOTIFY_LISTENERS: usize = 64;

pub fn create_listener(areas: u64) -> usize {
    mark_initialized();
    let h = alloc_handle();
    let mut n = super::lock_sdk(&NOTIFY, "gfwl.state.notify");
    if n.listeners.len() >= MAX_NOTIFY_LISTENERS
        && let Some(&oldest) = n.listeners.keys().min()
    {
        n.listeners.remove(&oldest);
    }
    let mut queue = VecDeque::new();
    n.retained.retain(|&(id, param)| {
        if area_matches(areas, id) {
            queue.push_back((id, param));
            false
        } else {
            true
        }
    });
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
pub(super) fn peer_v4(peer: PeerId) -> Ipv4Addr {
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
    static SUBSCRIBED: std::sync::Once = std::sync::Once::new();
    SUBSCRIBED.call_once(|| {
        net::subscribe(net::Front::Gfwl);
    });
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
    let lobby_id = super::lock_sdk(&enum_session::SESSIONS, "gfwl.state.sessions")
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

/// Writes the most recently accepted invite into a packed 84-byte `XINVITE_INFO`.
///
/// # Safety
/// - If `out_info` is non-null, it must be valid for writes of at least 84 bytes.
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
    // SAFETY: Caller guarantees non-null `out_info` has 84 writable bytes.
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
    if map.len() < 256 {
        map.insert(ctx_id, val);
    } else if let Some(slot) = map.get_mut(&ctx_id) {
        *slot = val;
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
    if map.len() < 256 {
        map.insert(prop_id, data.to_vec());
    } else if let Some(slot) = map.get_mut(&prop_id) {
        slot.clear();
        slot.extend_from_slice(data);
    }
}

pub fn get_user_property(prop_id: u32) -> Option<Vec<u8>> {
    super::lock_sdk(&USER_PROPS, "gfwl.state.user_props")
        .get(&prop_id)
        .cloned()
}

// --- XOVERLAPPED ------------------------------------------------------------------------

#[cfg(target_pointer_width = "32")]
struct OverlappedApc {
    status: u32,
    count: u32,
    routine: usize,
    overlapped: usize,
}

#[cfg(target_pointer_width = "32")]
crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn overlapped_completion_apc(param: usize) {
        if param == 0 {
            return;
        }
        // SAFETY: `param` was allocated with `Box::into_raw` in `complete_overlapped` and is
        // reclaimed exactly once here.
        let apc = unsafe { Box::from_raw(param as *mut OverlappedApc) };
        if apc.routine != 0 {
            // SAFETY: `pCompletionRoutine` follows the 32-bit `XOVERLAPPED` completion callback ABI.
            let f: unsafe extern "system" fn(u32, u32, *mut c_void) =
                unsafe { std::mem::transmute(apc.routine) };
            // SAFETY: Invokes the caller-supplied completion routine with the completed status,
            // count, and original `XOVERLAPPED` pointer without dereferencing it here.
            unsafe { f(apc.status, apc.count, apc.overlapped as *mut c_void) };
        }
    }
}

/// 32-bit `XOVERLAPPED` is 28 bytes (7 `u32`s):
///   +0: InternalLow, +4: InternalHigh, +8: InternalContext, +12: hEvent,
///   +16: pCompletionRoutine, +20: dwCompletionContext, +24: dwExtendedError.
///
/// # Safety
/// - If `overlapped` is non-null, it must point to a valid writable 28-byte `XOVERLAPPED` struct.
pub unsafe fn complete_overlapped(overlapped: *mut c_void, status: u32, count: u32) -> u32 {
    if overlapped.is_null() {
        return status;
    }
    // SAFETY: Caller guarantees non-null `overlapped` is a valid writable 28-byte `XOVERLAPPED`.
    unsafe {
        let words = overlapped.cast::<u32>();
        words.add(0).write_unaligned(status); // InternalLow
        words.add(1).write_unaligned(count); // InternalHigh
        words.add(2).write_unaligned(0); // InternalContext
        let event = words.add(3).read_unaligned() as usize as HANDLE;
        words.add(6).write_unaligned(status); // dwExtendedError
        #[cfg(target_pointer_width = "32")]
        {
            let routine = words.add(4).read_unaligned() as usize;
            if routine != 0 {
                use windows_sys::Win32::System::Threading::{GetCurrentThread, QueueUserAPC};
                // Per the Win32/GFWL `XOVERLAPPED` contract, the caller must keep `overlapped`
                // alive until the queued completion APC executes (or the wait completes).
                let apc = Box::into_raw(Box::new(OverlappedApc {
                    status,
                    count,
                    routine,
                    overlapped: overlapped as usize,
                }));
                if QueueUserAPC(
                    Some(overlapped_completion_apc),
                    GetCurrentThread(),
                    apc as usize,
                ) == 0
                {
                    drop(Box::from_raw(apc));
                }
            }
        }
        if !event.is_null() {
            SetEvent(event);
        }
    }
    ERROR_IO_PENDING
}

/// Reads the status and transferred count from a completed `XOVERLAPPED`.
///
/// # Safety
/// - If `overlapped` is non-null, it must point to a valid readable 28-byte `XOVERLAPPED` struct.
/// - If `result` is non-null, it must be valid for a `u32` write.
pub unsafe fn overlapped_result(overlapped: *mut c_void, result: *mut u32) -> u32 {
    if overlapped.is_null() {
        return ERROR_INVALID_PARAMETER;
    }
    // SAFETY: Caller guarantees non-null `overlapped` is a valid 28-byte `XOVERLAPPED` and `result` is writable.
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

/// Reads `dwExtendedError` from an `XOVERLAPPED` struct.
///
/// # Safety
/// - If `overlapped` is non-null, it must point to a valid readable 28-byte `XOVERLAPPED` struct.
pub unsafe fn overlapped_extended_error(overlapped: *mut c_void) -> u32 {
    if overlapped.is_null() {
        return ERROR_INVALID_PARAMETER;
    }
    // SAFETY: Caller guarantees non-null `overlapped` is a valid 28-byte `XOVERLAPPED`.
    unsafe { overlapped.cast::<u32>().add(6).read_unaligned() }
}

pub fn close_handle(h: usize) -> i32 {
    if h == 0 || h == INVALID_HANDLE_VALUE {
        return 0;
    }
    super::lock_sdk(&NOTIFY, "gfwl.state.notify")
        .listeners
        .remove(&h);
    super::lock_sdk(&enum_session::ENUMS, "gfwl.state.enums").remove(&h);
    let removed = super::lock_sdk(&enum_session::SESSIONS, "gfwl.state.sessions").remove(&h);
    if let Some(s) = removed
        && let (Some(lid), Some(lan)) = (s.lobby_id, net::lan())
    {
        let _ = lan.leave(&lid);
    }
    1
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_extra;
