//! Games where a player types the host's IP address: their socket calls to a peer's
//! stand-in address (198.18.x.y, shown in the overlay's Internet page) are redirected
//! through the forwarder (peerparty_core::fwd), so they work with internet players.
//! PeerParty's own servers on another PC (Photon's) are reached the same way, LAN or
//! not, so their host's firewall never has to let a player in: the forwarder runs in
//! every game once the LAN is up (it starts the LAN itself only for internet play).
//!
//! A connected UDP socket (`connect` on a datagram socket, as Photon's client does) is
//! connected to the forwarder's local socket for that peer and port, so its plain
//! `send` and `recv` work unhooked: the replies come from the address it connected to.
//!
//! Hooked: connect, WSAConnect, ConnectEx (handed out by WSAIoctl), sendto, WSASendTo,
//! recvfrom and WSARecvFrom. An overlapped WSARecvFrom that completes later has its
//! sender fixed when the game learns it finished, however it asks: its completion
//! routine, GetQueuedCompletionStatus(Ex), WSAGetOverlappedResult,
//! GetOverlappedResult(Ex) (padblock's detours, shared), a thread-pool IO object's
//! callback (CreateThreadpoolIo) or BindIoCompletionCallback's. The last two are wrapped
//! for socket and pipe handles only (GetFileType says "pipe" for both).
//! `PEERPARTY_SKIP=ipfwd` turns it off.

use peerparty_core::sync::traced::Mutex;
use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, OnceLock};

use peerparty_core::Event;
use peerparty_core::fwd::{self, Forwarder};
use retour::GenericDetour;

use crate::log;
use crate::sys::pe::Export;
use crate::sys::win::proc_addr;

type Connect = unsafe extern "system" fn(usize, *const u8, i32) -> i32;
type WsaConnect =
    unsafe extern "system" fn(usize, *const u8, i32, *mut u8, *mut u8, *mut u8, *mut u8) -> i32;
type SendTo = unsafe extern "system" fn(usize, *const u8, i32, i32, *const u8, i32) -> i32;
type WsaSendTo = unsafe extern "system" fn(
    usize,
    *const u8,
    u32,
    *mut u32,
    u32,
    *const u8,
    i32,
    *mut u8,
    *mut u8,
) -> i32;
type RecvFrom = unsafe extern "system" fn(usize, *mut u8, i32, i32, *mut u8, *mut i32) -> i32;
type WsaRecvFrom = unsafe extern "system" fn(
    usize,
    *const u8,
    u32,
    *mut u32,
    *mut u32,
    *mut u8,
    *mut i32,
    *mut u8,
    *mut u8,
) -> i32;
type Accept = unsafe extern "system" fn(usize, *mut u8, *mut i32) -> usize;
type WsaAccept = unsafe extern "system" fn(usize, *mut u8, *mut i32, *const u8, usize) -> usize;
type GetPeerName = unsafe extern "system" fn(usize, *mut u8, *mut i32) -> i32;
type GetAcceptExSockaddrs = unsafe extern "system" fn(
    *mut u8,
    u32,
    u32,
    u32,
    *mut *mut u8,
    *mut i32,
    *mut *mut u8,
    *mut i32,
);

macro_rules! detours {
    ($($(#[$meta:meta])* $name:ident : $ty:ty;)*) => {
        $(
            $(#[$meta])*
            static $name: OnceLock<GenericDetour<$ty>> = OnceLock::new();
        )*
    };
}

detours! {
    CONNECT: Connect;
    WSACONNECT: WsaConnect;
    SENDTO: SendTo;
    WSASENDTO: WsaSendTo;
    RECVFROM: RecvFrom;
    WSARECVFROM: WsaRecvFrom;
    ACCEPT: Accept;
    WSAACCEPT: WsaAccept;
    GETPEERNAME: GetPeerName;
    CLOSESOCKET: CloseSocket;
}
type CloseSocket = unsafe extern "system" fn(usize) -> i32;
static CONNECT_PROLOGUE: OnceLock<[u8; 14]> = OnceLock::new();

/// Whether PeerParty itself has hooked Winsock's connect (net.rs tells its own patch from
/// another module's).
pub fn hooks_connect() -> bool {
    CONNECT.get().is_some()
}

/// The first 14 bytes of Winsock's `connect` right after PeerParty armed its detour.
pub fn connect_prologue() -> Option<[u8; 14]> {
    CONNECT_PROLOGUE.get().copied()
}
static REAL_GETACCEPTEXSOCKADDRS: OnceLock<usize> = OnceLock::new();
const INVALID_SOCKET: usize = usize::MAX;

type WsaIoctl = unsafe extern "system" fn(
    usize,
    u32,
    *const u8,
    u32,
    *mut u8,
    u32,
    *mut u32,
    *mut u8,
    *mut u8,
) -> i32;
type ConnectEx =
    unsafe extern "system" fn(usize, *const u8, i32, *const u8, u32, *mut u32, *mut u8) -> i32;
type GetQueued = unsafe extern "system" fn(usize, *mut u32, *mut usize, *mut *mut u8, u32) -> i32;
type GetQueuedEx =
    unsafe extern "system" fn(usize, *mut OverlappedEntry, u32, *mut u32, u32, i32) -> i32;
type WsaGetResult = unsafe extern "system" fn(usize, *mut u8, *mut u32, i32, *mut u32) -> i32;
type Completion = unsafe extern "system" fn(u32, u32, *mut u8, u32);
type CreateTpIo = unsafe extern "system" fn(usize, usize, usize, usize) -> usize;
/// PTP_WIN32_IO_CALLBACK: instance, context, OVERLAPPED, IoResult, bytes, the IO object.
type TpIoCallback = unsafe extern "system" fn(usize, usize, *mut u8, u32, usize, usize);
type BindIo = unsafe extern "system" fn(usize, usize, u32) -> i32;

detours! {
    WSAIOCTL: WsaIoctl;
    GETQUEUED: GetQueued;
    GETQUEUED_EX: GetQueuedEx;
    WSAGETRESULT: WsaGetResult;
    CREATE_TP_IO: CreateTpIo;
    /// kernel32 has its own copy of CreateThreadpoolIo (Windows 11 24H2: it doesn't call
    /// kernelbase's), so both are detoured.
    CREATE_TP_IO_K32: CreateTpIo;
    BIND_IO: BindIo;
}
/// The routine BindIoCompletionCallback was first given for a socket: ours goes in its
/// place (it gets no context to say whose it is, so only one is stood in for; a
/// runtime's IO thread pool uses one for every handle).
static BIND_ROUTINE: OnceLock<usize> = OnceLock::new();

/// A thread-pool IO object's callback and context, behind ours.
struct TpWrap {
    callback: TpIoCallback,
    context: usize,
}
/// The provider's ConnectEx that WSAIoctl handed out first; ours goes out in its place.
static REAL_CONNECTEX: OnceLock<usize> = OnceLock::new();

/// OVERLAPPED_ENTRY.
#[repr(C)]
struct OverlappedEntry {
    key: usize,
    ov: *mut u8,
    internal: usize,
    bytes: u32,
}

/// An overlapped WSARecvFrom still in flight: its socket, where the game wants the
/// sender written (and that buffer's size), and its completion routine if it gave one.
///
/// A receive the game collects some way that isn't hooked leaves its entry behind, and
/// the OVERLAPPED may then carry another operation: an entry goes when the same
/// OVERLAPPED starts a send or a ConnectEx, a completion that names a socket must be
/// on this one, and the sender buffer must still be there to be read (L-93).
#[derive(Clone, Copy)]
struct Pending {
    socket: usize,
    from: usize,
    cap: i32,
    routine: Option<Completion>,
    /// The OVERLAPPED's hEvent when it had one: a game that waits on that event and then
    /// reads the result itself is seen through its wait (`completed_by_events`).
    event: usize,
}

/// OVERLAPPED's hEvent, after Internal, InternalHigh and the 8-byte offset.
const OV_EVENT: usize = 2 * size_of::<usize>() + 8;
/// STATUS_PENDING in OVERLAPPED.Internal: not finished yet.
const STATUS_PENDING: usize = 0x103;

/// The event an OVERLAPPED names (0 for none or one we can't read).
unsafe fn ov_event(ov: *mut u8) -> usize {
    if ov.is_null() || !crate::sys::read::readable(ov as usize, OV_EVENT + size_of::<usize>()) {
        return 0;
    }
    // The low bit only says "no completion port packet" for that call.
    unsafe { std::ptr::read_unaligned(ov.add(OV_EVENT).cast::<usize>()) & !1 }
}

/// A wait on `handles` returned with them signalled: receives noted with one of them as
/// their event that have finished (OVERLAPPED.Internal no longer STATUS_PENDING) get
/// their sender fixed, before the game reads it.
fn completed_by_events(handles: &[usize]) {
    if handles.is_empty() || !handles_may_match(handles) {
        return;
    }
    let candidates: Vec<usize> = {
        let t = crate::sys::lock(&PENDING);
        t.map
            .iter()
            .filter(|(_, p)| p.event != 0 && handles.contains(&p.event))
            .map(|(ov, _)| *ov)
            .collect()
    };
    for ov in candidates {
        if crate::sys::read::readable(ov, size_of::<usize>()) {
            let st = unsafe { std::ptr::read_volatile(ov as *const usize) };
            if st != STATUS_PENDING {
                completed(ov, st == 0);
            }
        }
    }
}

type WaitOne = unsafe extern "system" fn(usize, u32) -> u32;
type WaitOneEx = unsafe extern "system" fn(usize, u32, i32) -> u32;
type WaitMany = unsafe extern "system" fn(u32, *const usize, i32, u32) -> u32;
type WaitManyEx = unsafe extern "system" fn(u32, *const usize, i32, u32, i32) -> u32;
type WsaWaitEvents = unsafe extern "system" fn(u32, *const usize, i32, u32, i32) -> u32;
type WsaRecvMsg = unsafe extern "system" fn(usize, *mut u8, *mut u32, *mut u8, *mut u8) -> i32;
type WsaSendMsg =
    unsafe extern "system" fn(usize, *const u8, u32, *mut u32, *mut u8, *mut u8) -> i32;

static WAIT_ONE: OnceLock<GenericDetour<WaitOne>> = OnceLock::new();
static WAIT_ONE_EX: OnceLock<GenericDetour<WaitOneEx>> = OnceLock::new();
static WAIT_MANY: OnceLock<GenericDetour<WaitMany>> = OnceLock::new();
static WAIT_MANY_EX: OnceLock<GenericDetour<WaitManyEx>> = OnceLock::new();
static WSA_WAIT: OnceLock<GenericDetour<WsaWaitEvents>> = OnceLock::new();
static REAL_RECVMSG: OnceLock<usize> = OnceLock::new();
static REAL_SENDMSG: OnceLock<usize> = OnceLock::new();

/// WSAID_WSARECVMSG {f689d7c8-6f1f-436b-8a53-e54fe351c322} and WSAID_WSASENDMSG
/// {a441e712-754f-43ca-84a7-0dee44cf606d}, as laid out in memory.
const WSAID_WSARECVMSG: [u8; 16] = [
    0xc8, 0xd7, 0x89, 0xf6, 0x1f, 0x6f, 0x6b, 0x43, 0x8a, 0x53, 0xe5, 0x4f, 0xe3, 0x51, 0xc3, 0x22,
];
const WSAID_WSASENDMSG: [u8; 16] = [
    0x12, 0xe7, 0x41, 0xa4, 0x4f, 0x75, 0xca, 0x43, 0x84, 0xa7, 0x0d, 0xee, 0x44, 0xcf, 0x60, 0x6d,
];
/// WSAID_GETACCEPTEXSOCKADDRS {b5367df2-cbac-11cf-95ca-00805f48a192}, as laid out in memory.
const WSAID_GETACCEPTEXSOCKADDRS: [u8; 16] = [
    0xf2, 0x7d, 0x36, 0xb5, 0xac, 0xcb, 0xcf, 0x11, 0x95, 0xca, 0x00, 0x80, 0x5f, 0x48, 0xa1, 0x92,
];

/// The handles a wait that returned `r` found signalled: all of them for a wait-all, the
/// one it names otherwise (WAIT_OBJECT_0 + i). Read in place: no copy.
unsafe fn signalled<'a>(r: u32, n: u32, handles: *const usize, all: bool) -> &'a [usize] {
    if handles.is_null() || r >= n || n > 64 {
        return &[];
    }
    let hs = unsafe { std::slice::from_raw_parts(handles, n as usize) };
    if all {
        hs
    } else {
        &hs[r as usize..r as usize + 1]
    }
}

/// Whether a wait could have finished a receive we track: one noted with an event is
/// pending. Every wait in the game goes through these hooks (render, audio and pool
/// threads, thousands a second), and nearly always there's none: one atomic load.
fn waits_matter() -> bool {
    EVENT_PENDING.load(Ordering::Relaxed) != 0
}

#[inline]
fn event_bit_index(h: usize) -> usize {
    let x = (h as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    (x >> 58) as usize
}

#[inline]
fn event_bit(h: usize) -> u64 {
    1u64 << event_bit_index(h)
}

#[inline]
fn handles_may_match(handles: &[usize]) -> bool {
    let mask = EVENT_MASK.load(Ordering::Acquire);
    mask != 0
        && handles
            .iter()
            .any(|&h| h != 0 && (mask & event_bit(h)) != 0)
}

/// After a wait: fixes what finished, keeping the thread's last error.
fn after_wait(handles: &[usize]) {
    if handles.is_empty() || !handles_may_match(handles) {
        return;
    }
    let err = unsafe { windows_sys::Win32::Foundation::GetLastError() };
    completed_by_events(handles);
    unsafe { windows_sys::Win32::Foundation::SetLastError(err) };
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_wait_one(h: usize, ms: u32) -> u32 {
        let r = unsafe { WAIT_ONE.get().unwrap().call(h, ms) };
        if r == 0 && waits_matter() {
            after_wait(&[h]);
        }
        r
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_wait_one_ex(h: usize, ms: u32, alertable: i32) -> u32 {
        let r = unsafe { WAIT_ONE_EX.get().unwrap().call(h, ms, alertable) };
        if r == 0 && waits_matter() {
            after_wait(&[h]);
        }
        r
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_wait_many(n: u32, handles: *const usize, all: i32, ms: u32) -> u32 {
        let r = unsafe { WAIT_MANY.get().unwrap().call(n, handles, all, ms) };
        if waits_matter() {
            after_wait(unsafe { signalled(r, n, handles, all != 0) });
        }
        r
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_wait_many_ex(n: u32, handles: *const usize, all: i32, ms: u32, alertable: i32) -> u32 {
        let r = unsafe { WAIT_MANY_EX.get().unwrap().call(n, handles, all, ms, alertable) };
        if waits_matter() {
            after_wait(unsafe { signalled(r, n, handles, all != 0) });
        }
        r
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_wsa_wait(n: u32, events: *const usize, all: i32, ms: u32, alertable: i32) -> u32 {
        let r = unsafe { WSA_WAIT.get().unwrap().call(n, events, all, ms, alertable) };
        if waits_matter() {
            after_wait(unsafe { signalled(r, n, events, all != 0) });
        }
        r
    }
}

/// WSAMSG's name and namelen (the first two fields).
unsafe fn msg_name(msg: *const u8) -> (*mut u8, *mut i32) {
    if msg.is_null() {
        return (std::ptr::null_mut(), std::ptr::null_mut());
    }
    unsafe {
        (
            std::ptr::read_unaligned(msg.cast::<*mut u8>()),
            msg.add(size_of::<usize>()) as *mut i32,
        )
    }
}

crate::sys::ffi::ffi_fn! {
    /// WSARecvMsg (an extension function from WSAIoctl): its sender is fixed as
    /// WSARecvFrom's is, now or when it completes.
    unsafe extern "system" fn detour_recvmsg(s: usize, msg: *mut u8, got: *mut u32, ov: *mut u8, done: *mut u8) -> i32 {
        let real = unsafe { std::mem::transmute::<usize, WsaRecvMsg>(*REAL_RECVMSG.get().unwrap()) };
        let (from, fromlen) = unsafe { msg_name(msg) };
        let track = !ov.is_null() && !from.is_null() && (FWD.get().is_some() || crate::net::vlan::active());
        let mut routine = done;
        if track {
            let cap = unsafe { *fromlen };
            let orig = (!done.is_null()).then(|| unsafe { std::mem::transmute::<*mut u8, Completion>(done) });
            note_pending(ov as usize, Pending { socket: s, from: from as usize, cap, routine: orig, event: unsafe { ov_event(ov) } });
            if let Some(f) = orig {
                crate::sys::lock(&ROUTINES).insert(ov as usize, f);
                routine = completion_shim as *const () as *mut u8;
            }
        }
        let r = unsafe { real(s, msg, got, ov, routine) };
        let err = unsafe { windows_sys::Win32::Networking::WinSock::WSAGetLastError() };
        if r == 0 {
            if !from.is_null() && (!track || take_pending(ov as usize).is_some()) {
                unsafe { fix_from(s, from, fromlen) };
            }
        } else if track && err != WSA_IO_PENDING {
            take_pending(ov as usize);
            if routine != done {
                crate::sys::lock(&ROUTINES).remove(&(ov as usize));
            }
        }
        if r != 0 {
            unsafe { windows_sys::Win32::Networking::WinSock::WSASetLastError(err) };
        }
        r
    }
}

#[repr(C)]
struct WsaBuf {
    len: u32,
    buf: *const u8,
}

/// Gathers up to `max` bytes from a WSABUF array before an overlapped send can hand
/// the buffers back to the game's completion thread.
unsafe fn gather_wsabufs(bufs: *const u8, count: u32, max: usize) -> Option<Vec<u8>> {
    let out = unsafe { gather_wsabufs_any(bufs, count, max) }?;
    (!out.is_empty()).then_some(out)
}

/// Like `gather_wsabufs`, but also allows a 0-byte datagram.
unsafe fn gather_wsabufs_any(bufs: *const u8, count: u32, max: usize) -> Option<Vec<u8>> {
    if bufs.is_null() || count == 0 || count > 64 {
        return None;
    }
    let mut total = 0usize;
    for i in 0..count as usize {
        let b = unsafe { std::ptr::read_unaligned(bufs.cast::<WsaBuf>().add(i)) };
        total = total.checked_add(b.len as usize)?;
        if total > max {
            return None;
        }
    }
    let mut out = Vec::with_capacity(total);
    for i in 0..count as usize {
        let b = unsafe { std::ptr::read_unaligned(bufs.cast::<WsaBuf>().add(i)) };
        if b.len == 0 {
            continue;
        }
        if b.buf.is_null() {
            return None;
        }
        out.extend_from_slice(unsafe { std::slice::from_raw_parts(b.buf, b.len as usize) });
    }
    Some(out)
}

/// WSAMSG's lpBuffers and dwBufferCount (offsets 2*ptr and 3*ptr on both x64 and x86).
unsafe fn msg_buffers(msg: *const u8) -> (*const u8, u32) {
    if msg.is_null() {
        return (std::ptr::null(), 0);
    }
    let bufs =
        unsafe { std::ptr::read_unaligned(msg.add(2 * size_of::<usize>()).cast::<*const u8>()) };
    let count = unsafe { std::ptr::read_unaligned(msg.add(3 * size_of::<usize>()).cast::<u32>()) };
    (bufs, count)
}

/// Checks if an outbound UDP send is a game LAN broadcast/multicast to relay to remote peers.
unsafe fn broadcast_target(
    s: usize,
    to: *const u8,
    len: i32,
) -> Option<(&'static Arc<Forwarder>, u16, SocketAddrV4)> {
    let f = FWD.get()?;
    if !f.has_relay_peers() {
        return None;
    }
    let (dest, v6) = unsafe { parse(to, len) }?;
    if fwd::is_routable(*dest.ip())
        || fwd::is_excluded_broadcast(dest)
        || !f.is_broadcast_dest(*dest.ip())
        || !unsafe { is_datagram(s) }
    {
        return None;
    }
    let local = unsafe { local_port(s, v6) }?;
    Some((f, local, dest))
}

const WSAMSG_SIZE: usize = if cfg!(target_pointer_width = "64") {
    56
} else {
    28
};

/// Calls `f` with a stack copy of `WSAMSG` whose `name`/`namelen` point to `addr`/`len`.
unsafe fn with_wsamsg_addr<R>(
    msg: *const u8,
    addr: *const u8,
    len: i32,
    f: impl FnOnce(*const u8) -> R,
) -> R {
    let mut copy = [0u8; WSAMSG_SIZE];
    unsafe {
        std::ptr::copy_nonoverlapping(msg, copy.as_mut_ptr(), WSAMSG_SIZE);
        std::ptr::write_unaligned(copy.as_mut_ptr().cast::<*const u8>(), addr);
        std::ptr::write_unaligned(copy.as_mut_ptr().add(size_of::<usize>()).cast::<i32>(), len);
    }
    f(copy.as_ptr())
}

enum UdpSendKind {
    Sync {
        len: i32,
    },
    Wsa {
        sent: *mut u32,
        ov: *mut u8,
        done: *mut u8,
    },
}

/// Shared UDP VLAN/forwarder/broadcast dispatch for `WSASendMsg`, `sendto`, and `WSASendTo`.
unsafe fn dispatch_udp_send(
    s: usize,
    to: *const u8,
    len: i32,
    kind: UdpSendKind,
    gather: impl Fn(usize, bool) -> Option<Vec<u8>>,
    send_to: impl Fn(*const u8, i32, *mut u32, *mut u8, *mut u8) -> i32,
    send_orig: impl FnOnce() -> i32,
) -> i32 {
    let (wsa_sent, wsa_ov, wsa_done) = match kind {
        UdpSendKind::Sync { .. } => (
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        ),
        UdpSendKind::Wsa { sent, ov, done } => (sent, ov, done),
    };
    if crate::net::vlan::active() && !crate::net::vlan::bypassed() && !to.is_null() {
        // PeerParty sockets that bypassed bind() (such as try_clone() duplicates) aren't
        // in OWN_SOCKETS yet; detect them once on first send so vlan doesn't rewrite
        // their replies before udp_target() runs.
        let own = match crate::net::vlan::own_socket_cached(s) {
            Some(own) => own,
            None => {
                let own = !crate::net::vlan::is_tracked_socket(s)
                    && crate::net::vlan::caller_is_peerparty();
                crate::net::vlan::note_socket_owner(s, own);
                own
            }
        };
        match if own {
            crate::net::vlan::UdpSendAction::Pass
        } else {
            unsafe { crate::net::vlan::plan_udp_send(s, to, len) }
        } {
            crate::net::vlan::UdpSendAction::Pass => {}
            crate::net::vlan::UdpSendAction::Refuse(err) => {
                unsafe { windows_sys::Win32::Networking::WinSock::WSASetLastError(err) };
                return -1;
            }
            crate::net::vlan::UdpSendAction::Rewrite(buf) => {
                return send_to(buf.as_ptr(), len.min(ADDR_MAX), wsa_sent, wsa_ov, wsa_done);
            }
            crate::net::vlan::UdpSendAction::FanOut {
                targets,
                v6,
                local_port,
                dest,
            } => {
                let need_payload = FWD.get().is_some_and(|f| f.has_relay_peers())
                    || (matches!(kind, UdpSendKind::Wsa { .. })
                        && targets.is_empty()
                        && !wsa_sent.is_null());
                let payload = if need_payload {
                    gather(fwd::MAX_BROADCAST_PAYLOAD, false)
                } else {
                    None
                };
                if let Some(f) = FWD.get()
                    && f.has_relay_peers()
                    && let Some(p) = &payload
                {
                    f.relay_broadcast(local_port, dest, p);
                }
                match kind {
                    UdpSendKind::Sync { len: sync_len } => {
                        let mut sent = sync_len;
                        for t in targets {
                            let buf = unsafe { rewritten(to, len, t, v6) };
                            let r = send_to(
                                buf.as_ptr(),
                                len.min(ADDR_MAX),
                                std::ptr::null_mut(),
                                std::ptr::null_mut(),
                                std::ptr::null_mut(),
                            );
                            if r >= 0 {
                                sent = r;
                            }
                        }
                        return sent;
                    }
                    UdpSendKind::Wsa { sent, ov, done } => {
                        let mut last_rc = 0;
                        let mut dummy_sent = 0u32;
                        for (i, t) in targets.iter().enumerate() {
                            let buf = unsafe { rewritten(to, len, *t, v6) };
                            let (t_sent, t_ov, t_done) = if i + 1 == targets.len() {
                                (sent, ov, done)
                            } else {
                                (
                                    &mut dummy_sent as *mut u32,
                                    std::ptr::null_mut(),
                                    std::ptr::null_mut(),
                                )
                            };
                            last_rc =
                                send_to(buf.as_ptr(), len.min(ADDR_MAX), t_sent, t_ov, t_done);
                        }
                        if targets.is_empty() {
                            if (!ov.is_null() || !done.is_null())
                                && let Some(sink) = crate::net::vlan::overlapped_sink_addr()
                            {
                                let buf = unsafe { rewritten(to, len, sink, v6) };
                                return send_to(buf.as_ptr(), len.min(ADDR_MAX), sent, ov, done);
                            }
                            if !sent.is_null() {
                                unsafe { *sent = payload.as_ref().map_or(0, |p| p.len() as u32) };
                            }
                        }
                        return last_rc;
                    }
                }
            }
            crate::net::vlan::UdpSendAction::ExternalVia(ext, dest, v6) => {
                if let Some(p) = gather(65_507, true) {
                    return match ext.send_to(&p, dest) {
                        Ok(n) => match kind {
                            UdpSendKind::Sync { .. } => n as i32,
                            UdpSendKind::Wsa { sent, ov, done } => {
                                if (!ov.is_null() || !done.is_null())
                                    && let Some(sink) = crate::net::vlan::overlapped_sink_addr()
                                {
                                    let buf = unsafe { rewritten(to, len, sink, v6) };
                                    return send_to(
                                        buf.as_ptr(),
                                        len.min(ADDR_MAX),
                                        sent,
                                        ov,
                                        done,
                                    );
                                }
                                if !sent.is_null() {
                                    unsafe { *sent = n as u32 };
                                }
                                0
                            }
                        },
                        Err(e) => {
                            unsafe {
                                windows_sys::Win32::Networking::WinSock::WSASetLastError(
                                    e.raw_os_error().unwrap_or(10051),
                                )
                            };
                            -1
                        }
                    };
                }
            }
        }
    }
    if let Some(buf) = unsafe { udp_target(s, to, len) } {
        return send_to(buf.as_ptr(), len.min(ADDR_MAX), wsa_sent, wsa_ov, wsa_done);
    }
    match kind {
        UdpSendKind::Sync { .. } => {
            let r = send_orig();
            if r > 0 && (r as usize) <= fwd::MAX_BROADCAST_PAYLOAD {
                let err = unsafe { windows_sys::Win32::Networking::WinSock::WSAGetLastError() };
                if let Some((f, local, dest)) = unsafe { broadcast_target(s, to, len) }
                    && let Some(payload) = gather(r as usize, false)
                {
                    let n = (r as usize).min(payload.len());
                    f.relay_broadcast(local, dest, &payload[..n]);
                }
                unsafe { windows_sys::Win32::Networking::WinSock::WSASetLastError(err) };
            }
            r
        }
        UdpSendKind::Wsa { .. } => {
            let bcast = unsafe { broadcast_target(s, to, len) }.and_then(|(f, local, dest)| {
                gather(fwd::MAX_BROADCAST_PAYLOAD, false).map(|p| (f, local, dest, p))
            });
            let r = send_orig();
            if let Some((f, local, dest, payload)) = bcast {
                let err = unsafe { windows_sys::Win32::Networking::WinSock::WSAGetLastError() };
                if r == 0 || err == WSA_IO_PENDING {
                    f.relay_broadcast(local, dest, &payload);
                }
                unsafe { windows_sys::Win32::Networking::WinSock::WSASetLastError(err) };
            }
            r
        }
    }
}

crate::sys::ffi::ffi_fn! {
    /// WSASendMsg: a datagram to a virtual LAN peer or stand-in goes where sendto's would;
    /// a game broadcast fans out to local virtual LAN slots and relays to remote peers.
    #[inline(never)]
    unsafe extern "system" fn detour_sendmsg(s: usize, msg: *const u8, flags: u32, sent: *mut u32, ov: *mut u8, done: *mut u8) -> i32 {
        let real = unsafe { std::mem::transmute::<usize, WsaSendMsg>(*REAL_SENDMSG.get().unwrap()) };
        overlapped_reused(ov as usize);
        let (to, len) = unsafe { msg_name(msg) };
        let len = if len.is_null() { 0 } else { unsafe { *len } };
        unsafe {
            dispatch_udp_send(
                s,
                to,
                len,
                UdpSendKind::Wsa { sent, ov, done },
                |max, allow_empty| {
                    let (bufs, count) = msg_buffers(msg);
                    if allow_empty { gather_wsabufs_any(bufs, count, max) } else { gather_wsabufs(bufs, count, max) }
                },
                |addr, alen, t_sent, t_ov, t_done| {
                    with_wsamsg_addr(msg, addr, alen, |m| real(s, m, flags, t_sent, t_ov, t_done))
                },
                || real(s, msg, flags, sent, ov, done),
            )
        }
    }
}

struct PendingTable {
    map: HashMap<usize, Pending>,
    /// Per-bit refcount for `EVENT_MASK` (one bucket per bit of the 64-bit bloom filter).
    event_buckets: [u16; 64],
    /// Total entries in `map` with `event != 0`.
    event_count: usize,
    /// Cached 64-bit mask matching non-zero entries of `event_buckets`.
    event_mask: u64,
}

impl PendingTable {
    fn new() -> Self {
        Self {
            map: HashMap::new(),
            event_buckets: [0; 64],
            event_count: 0,
            event_mask: 0,
        }
    }

    fn inc_event(&mut self, event: usize) {
        if event == 0 {
            return;
        }
        let idx = event_bit_index(event);
        let prev = self.event_buckets[idx];
        self.event_buckets[idx] = prev.saturating_add(1);
        self.event_count += 1;
        if prev == 0 {
            self.event_mask |= 1u64 << idx;
        }
    }

    fn dec_event(&mut self, event: usize) {
        if event == 0 {
            return;
        }
        let idx = event_bit_index(event);
        let next = self.event_buckets[idx].saturating_sub(1);
        self.event_buckets[idx] = next;
        self.event_count = self.event_count.saturating_sub(1);
        if next == 0 {
            self.event_mask &= !(1u64 << idx);
        }
    }

    fn publish_counts(&self) {
        EVENT_MASK.store(self.event_mask, Ordering::Release);
        EVENT_PENDING.store(self.event_count, Ordering::Release);
        ANY_PENDING.store(!self.map.is_empty(), Ordering::Relaxed);
    }

    fn insert(&mut self, ov: usize, p: Pending) {
        let new_event = p.event;
        let old_event = self.map.insert(ov, p).map_or(0, |o| o.event);
        if old_event != new_event {
            self.dec_event(old_event);
            self.inc_event(new_event);
            self.publish_counts();
        } else {
            ANY_PENDING.store(true, Ordering::Relaxed);
        }
    }

    fn remove(&mut self, ov: usize) -> Option<Pending> {
        let p = self.map.remove(&ov)?;
        if p.event != 0 {
            self.dec_event(p.event);
            self.publish_counts();
        } else if self.map.is_empty() {
            ANY_PENDING.store(false, Ordering::Relaxed);
        }
        Some(p)
    }

    fn retain_routines(&mut self) {
        let mut dropped_events = false;
        let buckets = &mut self.event_buckets;
        let count = &mut self.event_count;
        let mask = &mut self.event_mask;
        self.map.retain(|_, p| {
            if p.routine.is_some() {
                true
            } else {
                if p.event != 0 {
                    let idx = event_bit_index(p.event);
                    let next = buckets[idx].saturating_sub(1);
                    buckets[idx] = next;
                    *count = count.saturating_sub(1);
                    if next == 0 {
                        *mask &= !(1u64 << idx);
                    }
                    dropped_events = true;
                }
                false
            }
        });
        if dropped_events || self.map.is_empty() {
            self.publish_counts();
        }
    }

    #[cfg(test)]
    fn clear(&mut self) {
        self.map.clear();
        self.event_buckets = [0; 64];
        self.event_count = 0;
        self.event_mask = 0;
        self.publish_counts();
    }
}

/// Receives in flight, by their OVERLAPPED. ANY_PENDING spares the completion hooks a
/// lock when there are none.
static PENDING: LazyLock<Mutex<PendingTable>> =
    LazyLock::new(|| Mutex::new("net.ipfwd.pending", PendingTable::new()));
static ANY_PENDING: AtomicBool = AtomicBool::new(false);
/// How many of those name an event (`Pending::event`): only then can a wait finish one.
static EVENT_PENDING: AtomicUsize = AtomicUsize::new(0);
/// 64-bit bloom filter over active `Pending::event` handles so unrelated waits skip `PENDING`.
static EVENT_MASK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// More than this many in flight: the game collects them some way that isn't hooked,
/// so the table is cleared rather than grown.
const MAX_PENDING: usize = 4096;

const SIO_GET_EXTENSION_FUNCTION_POINTER: u32 = 0xC800_0006;
/// WSAID_CONNECTEX, {25a207b9-ddf3-4660-8ee9-76e58c74063e}, as laid out in memory.
const WSAID_CONNECTEX: [u8; 16] = [
    0xb9, 0x07, 0xa2, 0x25, 0xf3, 0xdd, 0x60, 0x46, 0x8e, 0xe9, 0x76, 0xe5, 0x8c, 0x74, 0x06, 0x3e,
];
const WSA_IO_PENDING: i32 = 997;
const WSA_IO_INCOMPLETE: i32 = 996;

static FWD: OnceLock<Arc<Forwarder>> = OnceLock::new();

/// Whether the forwarder runs (internet play is on and winsock is hooked): typed-IP
/// addresses (stand-ins) then reach internet peers.
pub fn active() -> bool {
    FWD.get().is_some()
}

/// The internet peer behind a client a server in this process sees at `addr`: a
/// stand-in (a rewritten datagram sender), one of our UDP aliases, or the loopback end
/// of a stream we opened to the game.
pub fn forwarded_peer(addr: std::net::SocketAddr) -> Option<peerparty_core::PeerId> {
    let f = FWD.get()?;
    let mapped = match addr.ip() {
        std::net::IpAddr::V4(v4) => Some(v4),
        std::net::IpAddr::V6(v6) => v6.to_ipv4_mapped(),
    };
    if let Some(v4) = mapped
        && fwd::is_routable(v4)
    {
        return f.peer_at(v4);
    }
    f.forwarded_peer(addr)
}

const AF_INET: u16 = 2;
const AF_INET6: u16 = 23;

/// Whether internet play is configured (a room code or public sessions): only then do
/// typed-IP games need the forwarder (on a LAN they reach each other's real addresses).
pub(crate) fn internet_configured() -> bool {
    let c = crate::config::HookConfig::global();
    c.room.is_some() || c.public == Some(true)
}

/// ws2_32.dll loaded: hooks its socket calls (shared by `ipfwd` and `vlan`) and starts
/// the engine and forwarder on a thread of their own when `ipfwd` is on.
pub fn attach_winsock(exports: &[Export]) -> usize {
    let ipfwd_on = crate::net::enabled() && !crate::net::skip("ipfwd");
    let vlan_on = crate::net::vlan::enabled();
    if !ipfwd_on && !vlan_on {
        return 0;
    }
    let mut n = 0;
    n += hook_one(exports, "connect", |a| {
        let ok = arm(
            &CONNECT,
            unsafe { std::mem::transmute::<*const (), Connect>(a) },
            detour_connect,
            "connect",
        );
        if ok {
            let mut bytes = [0u8; 14];
            unsafe {
                std::ptr::copy_nonoverlapping(a as *const u8, bytes.as_mut_ptr(), bytes.len())
            };
            let _ = CONNECT_PROLOGUE.set(bytes);
        }
        ok
    });
    n += hook_one(exports, "WSAConnect", |a| {
        arm(
            &WSACONNECT,
            unsafe { std::mem::transmute::<*const (), WsaConnect>(a) },
            detour_wsaconnect,
            "WSAConnect",
        )
    });
    n += hook_one(exports, "sendto", |a| {
        arm(
            &SENDTO,
            unsafe { std::mem::transmute::<*const (), SendTo>(a) },
            detour_sendto,
            "sendto",
        )
    });
    n += hook_one(exports, "WSASendTo", |a| {
        arm(
            &WSASENDTO,
            unsafe { std::mem::transmute::<*const (), WsaSendTo>(a) },
            detour_wsasendto,
            "WSASendTo",
        )
    });
    n += hook_one(exports, "recvfrom", |a| {
        arm(
            &RECVFROM,
            unsafe { std::mem::transmute::<*const (), RecvFrom>(a) },
            detour_recvfrom,
            "recvfrom",
        )
    });
    n += hook_one(exports, "WSARecvFrom", |a| {
        arm(
            &WSARECVFROM,
            unsafe { std::mem::transmute::<*const (), WsaRecvFrom>(a) },
            detour_wsarecvfrom,
            "WSARecvFrom",
        )
    });
    n += hook_one(exports, "accept", |a| {
        arm(
            &ACCEPT,
            unsafe { std::mem::transmute::<*const (), Accept>(a) },
            detour_accept,
            "accept",
        )
    });
    n += hook_one(exports, "WSAAccept", |a| {
        arm(
            &WSAACCEPT,
            unsafe { std::mem::transmute::<*const (), WsaAccept>(a) },
            detour_wsaaccept,
            "WSAAccept",
        )
    });
    n += hook_one(exports, "getpeername", |a| {
        arm(
            &GETPEERNAME,
            unsafe { std::mem::transmute::<*const (), GetPeerName>(a) },
            detour_getpeername,
            "getpeername",
        )
    });
    n += hook_one(exports, "WSAIoctl", |a| {
        arm(
            &WSAIOCTL,
            unsafe { std::mem::transmute::<*const (), WsaIoctl>(a) },
            detour_wsaioctl,
            "WSAIoctl",
        )
    });
    n += hook_one(exports, "WSAGetOverlappedResult", |a| {
        arm(
            &WSAGETRESULT,
            unsafe { std::mem::transmute::<*const (), WsaGetResult>(a) },
            detour_wsagetresult,
            "WSAGetOverlappedResult",
        )
    });
    if !vlan_on {
        n += hook_one(exports, "closesocket", |a| {
            arm(
                &CLOSESOCKET,
                unsafe { std::mem::transmute::<*const (), CloseSocket>(a) },
                detour_closesocket,
                "closesocket",
            )
        });
    }
    // IO completion ports and thread-pool IO live in kernelbase (kernel32's call there).
    if let Some(kb) = module("kernelbase.dll") {
        if let Some(a) = proc_addr(kb, c"GetQueuedCompletionStatus") {
            n += usize::from(arm(
                &GETQUEUED,
                unsafe { std::mem::transmute::<usize, GetQueued>(a) },
                detour_getqueued,
                "GetQueuedCompletionStatus",
            ));
        }
        if let Some(a) = proc_addr(kb, c"GetQueuedCompletionStatusEx") {
            n += usize::from(arm(
                &GETQUEUED_EX,
                unsafe { std::mem::transmute::<usize, GetQueuedEx>(a) },
                detour_getqueued_ex,
                "GetQueuedCompletionStatusEx",
            ));
        }
        if let Some(a) = proc_addr(kb, c"CreateThreadpoolIo") {
            n += usize::from(arm(
                &CREATE_TP_IO,
                unsafe { std::mem::transmute::<usize, CreateTpIo>(a) },
                detour_create_tp_io,
                "CreateThreadpoolIo",
            ));
        }
        // Waits on an OVERLAPPED's event, after which a game reads the result itself.
        if let Some(a) = proc_addr(kb, c"WaitForSingleObject") {
            n += usize::from(arm(
                &WAIT_ONE,
                unsafe { std::mem::transmute::<usize, WaitOne>(a) },
                detour_wait_one,
                "WaitForSingleObject",
            ));
        }
        if let Some(a) = proc_addr(kb, c"WaitForSingleObjectEx") {
            n += usize::from(arm(
                &WAIT_ONE_EX,
                unsafe { std::mem::transmute::<usize, WaitOneEx>(a) },
                detour_wait_one_ex,
                "WaitForSingleObjectEx",
            ));
        }
        if let Some(a) = proc_addr(kb, c"WaitForMultipleObjects") {
            n += usize::from(arm(
                &WAIT_MANY,
                unsafe { std::mem::transmute::<usize, WaitMany>(a) },
                detour_wait_many,
                "WaitForMultipleObjects",
            ));
        }
        if let Some(a) = proc_addr(kb, c"WaitForMultipleObjectsEx") {
            n += usize::from(arm(
                &WAIT_MANY_EX,
                unsafe { std::mem::transmute::<usize, WaitManyEx>(a) },
                detour_wait_many_ex,
                "WaitForMultipleObjectsEx",
            ));
        }
    }
    n += hook_one(exports, "WSAWaitForMultipleEvents", |a| {
        arm(
            &WSA_WAIT,
            unsafe { std::mem::transmute::<*const (), WsaWaitEvents>(a) },
            detour_wsa_wait,
            "WSAWaitForMultipleEvents",
        )
    });
    // kernel32's own code, on ntdll's thread pool.
    if let Some(k32) = module("kernel32.dll") {
        if let Some(a) = proc_addr(k32, c"BindIoCompletionCallback") {
            n += usize::from(arm(
                &BIND_IO,
                unsafe { std::mem::transmute::<usize, BindIo>(a) },
                detour_bind_io,
                "BindIoCompletionCallback",
            ));
        }
        let kb = module("kernelbase.dll").and_then(|kb| proc_addr(kb, c"CreateThreadpoolIo"));
        if let Some(a) = proc_addr(k32, c"CreateThreadpoolIo").map(|a| unsafe { past_jump(a) })
            && Some(a) != kb
        {
            n += usize::from(arm(
                &CREATE_TP_IO_K32,
                unsafe { std::mem::transmute::<usize, CreateTpIo>(a) },
                detour_create_tp_io_k32,
                "kernel32 CreateThreadpoolIo",
            ));
        }
    }
    // GetOverlappedResult(Ex): shared dispatcher in `overlapped` notifies both ipfwd and input::hid.
    n += crate::overlapped::install();
    if n > 0 && ipfwd_on {
        STARTING.store(true, Ordering::Relaxed);
        if std::thread::Builder::new().name("peerparty-ipfwd-start".into()).spawn(|| {
            // Internet play needs the LAN now (a typed-IP game has nothing else to start
            // it), once this process is the game rather than its starter; otherwise it
            // waits for whatever starts it (a game SDK, or native-LAN socket activity in
            // virtual LAN mode), so a dedicated server still says it's one first.
            let lan = if internet_configured() {
                lan_once_the_game()
            } else {
                loop {
                    if let Some(l) = crate::net::lan_if_started() {
                        break Some(l);
                    }
                    if crate::net::vlan::lan_wanted() {
                        break lan_once_the_game();
                    }
                    std::thread::sleep(std::time::Duration::from_millis(250));
                }
            };
            let Some(lan) = lan else {
                STARTING.store(false, Ordering::Relaxed);
                return;
            };
            let f = Forwarder::new(lan.clone(), Some(crate::net::pump), core_log);
            if crate::net::vlan::active() {
                crate::net::vlan::sync_forwarder(&f);
            }
            f.ensure_pump();
            if FWD.set(f).is_ok() {
                log!("ipfwd: on; games that ask for an IP reach internet players at their 198.18.x.y address (overlay: Internet), and other PCs' Photon servers are reached over PeerParty");
            }
            STARTING.store(false, Ordering::Relaxed);
        }).is_err() {
            STARTING.store(false, Ordering::Relaxed);
        }
    }
    n
}

/// How long a process with no game SDK waits before it takes itself for the game, with
/// no program it started still to say whether it is; and at most, one still to say.
const STARTER_WAIT: std::time::Duration = std::time::Duration::from_secs(3);
const STARTER_WAIT_MAX: std::time::Duration = std::time::Duration::from_secs(30);

/// The LAN for internet play, started here once this process is the game: a game SDK
/// loaded, or STARTER_WAIT passed with no program it started pending. A starter that
/// hands the game to a program it started never starts one: it would take this PC's
/// first player slot (its name, its saves), and the game would be the second player,
/// "Name (2)". Whatever starts it first meanwhile (a game SDK) is used.
fn lan_once_the_game() -> Option<&'static peerparty_core::Lan> {
    let since = std::time::Instant::now();
    loop {
        if let Some(l) = crate::net::lan_if_started() {
            return Some(l);
        }
        if crate::ipc::handed_over() {
            log!("ipfwd: a program this one started is the game; no LAN in this one");
            return None;
        }
        let waited = since.elapsed();
        if crate::child::sdk_seen()
            || (waited >= STARTER_WAIT && !crate::child::starter_pending())
            || waited >= STARTER_WAIT_MAX
        {
            return crate::net::lan();
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

fn core_log(line: &str) {
    log!("{line}");
}

/// An engine event (net.rs hands every one over): channel events for the forwarder,
/// and the address to type for a player who arrives over the internet.
pub fn event(ev: &Event) {
    let Some(f) = FWD.get() else { return };
    if Forwarder::wants(ev) {
        f.event(ev);
    }
    if matches!(ev, Event::PeerJoined(_) | Event::PeerLeft(_)) && crate::net::vlan::active() {
        crate::net::vlan::sync_forwarder(f);
    }
    if let Event::PeerJoined(peer) = ev
        && let Some(lan) = crate::net::lan_if_started()
        && lan
            .peer_ip(*peer)
            .is_some_and(|ip| matches!(ip, std::net::IpAddr::V4(v) if fwd::is_stand_in(v)))
    {
        let name = lan.peer_name(*peer).unwrap_or_default();
        log!(
            "ipfwd: {name} is at {} for games that ask for an IP",
            Forwarder::address_of(*peer)
        );
    }
}

fn module(name: &str) -> Option<windows_sys::Win32::Foundation::HMODULE> {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let m = unsafe { GetModuleHandleW(wide.as_ptr()) };
    (!m.is_null()).then_some(m)
}

/// Where a function that starts with a `jmp rel32` (kernel32's exports that lead to
/// their code elsewhere in kernel32) really starts; else `a`.
unsafe fn past_jump(a: usize) -> usize {
    let p = a as *const u8;
    if unsafe { *p } == 0xE9 {
        let rel = unsafe { std::ptr::read_unaligned(p.add(1).cast::<i32>()) };
        return (a as isize + 5 + rel as isize) as usize;
    }
    a
}
fn hook_one(exports: &[Export], name: &str, install: impl FnOnce(*const ()) -> bool) -> usize {
    crate::sys::detour::hook_one(exports, "ipfwd", name, install)
}

fn arm<T>(slot: &OnceLock<GenericDetour<T>>, target: T, detour: T, label: &str) -> bool
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    crate::sys::detour::arm(slot, target, detour, "ipfwd", label)
}

/// A socket address the game passed: IPv4, or IPv4-mapped IPv6 (`true`).
unsafe fn parse(sa: *const u8, len: i32) -> Option<(SocketAddrV4, bool)> {
    if sa.is_null() || len < 16 {
        return None;
    }
    let b = unsafe { std::slice::from_raw_parts(sa, (len as usize).min(28)) };
    let port = u16::from_be_bytes([b[2], b[3]]);
    match u16::from_le_bytes([b[0], b[1]]) {
        AF_INET => Some((
            SocketAddrV4::new(Ipv4Addr::new(b[4], b[5], b[6], b[7]), port),
            false,
        )),
        AF_INET6 if b.len() >= 24 => {
            let a: [u8; 16] = b[8..24].try_into().ok()?;
            std::net::Ipv6Addr::from(a)
                .to_ipv4_mapped()
                .map(|v4| (SocketAddrV4::new(v4, port), true))
        }
        _ => None,
    }
}

/// Writes `to` over the address part of `sa` (its family kept, clearing `sin6_scope_id`
/// on IPv6 buffers of full size so IPv4-mapped stand-ins carry no stale link scope).
unsafe fn put(sa: *mut u8, to: SocketAddrV4, v6: bool, len: i32) {
    let n = if v6 {
        if len >= 28 { 28 } else { 24 }
    } else {
        8
    };
    let b = unsafe { std::slice::from_raw_parts_mut(sa, n) };
    b[2..4].copy_from_slice(&to.port().to_be_bytes());
    if v6 {
        b[8..24].copy_from_slice(&to.ip().to_ipv6_mapped().octets());
        if n >= 28 {
            b[24..28].copy_from_slice(&0u32.to_ne_bytes());
        }
    } else {
        b[4..8].copy_from_slice(&to.ip().octets());
    }
}

/// A copy of the game's address with `to` in it.
/// The size of what `rewritten` hands back (a sockaddr_in6, the larger). The length
/// Winsock is told with it is cut to this: a game's own may be a SOCKADDR_STORAGE's,
/// and Winsock would read that far past the end of ours.
const ADDR_MAX: i32 = 28;

/// A socket address from recvfrom/accept/getpeername: IPv4, IPv4-mapped IPv6 (`true`,
/// normalized to `SocketAddr::V4`), or native IPv6 (`true`, e.g. `[::1]`).
unsafe fn parse_addr(sa: *const u8, len: i32) -> Option<(std::net::SocketAddr, bool)> {
    if sa.is_null() || len < 16 {
        return None;
    }
    let b = unsafe { std::slice::from_raw_parts(sa, (len as usize).min(28)) };
    let port = u16::from_be_bytes([b[2], b[3]]);
    match u16::from_le_bytes([b[0], b[1]]) {
        AF_INET => Some((
            std::net::SocketAddr::V4(SocketAddrV4::new(
                Ipv4Addr::new(b[4], b[5], b[6], b[7]),
                port,
            )),
            false,
        )),
        AF_INET6 if b.len() >= 24 => {
            let a: [u8; 16] = b[8..24].try_into().ok()?;
            let ip6 = std::net::Ipv6Addr::from(a);
            match ip6.to_ipv4_mapped() {
                Some(v4) => Some((std::net::SocketAddr::V4(SocketAddrV4::new(v4, port)), true)),
                None => Some((
                    std::net::SocketAddr::V6(std::net::SocketAddrV6::new(ip6, port, 0, 0)),
                    true,
                )),
            }
        }
        _ => None,
    }
}

unsafe fn rewritten(sa: *const u8, len: i32, to: SocketAddrV4, v6: bool) -> [u8; 28] {
    let mut buf = [0u8; 28];
    let n = (len as usize).min(28);
    unsafe {
        std::ptr::copy_nonoverlapping(sa, buf.as_mut_ptr(), n);
        put(buf.as_mut_ptr(), to, v6, n as i32);
    }
    buf
}

unsafe fn rewritten_addr(
    sa: *const u8,
    len: i32,
    to: std::net::SocketAddr,
    v6: bool,
) -> Option<[u8; 28]> {
    match (to, v6) {
        (std::net::SocketAddr::V4(a), _) => Some(unsafe { rewritten(sa, len, a, v6) }),
        (std::net::SocketAddr::V6(a), true) if len >= 28 => {
            let mut buf = [0u8; 28];
            unsafe { std::ptr::copy_nonoverlapping(sa, buf.as_mut_ptr(), 28) };
            buf[2..4].copy_from_slice(&a.port().to_be_bytes());
            buf[8..24].copy_from_slice(&a.ip().octets());
            buf[24..28].copy_from_slice(&0u32.to_ne_bytes());
            Some(buf)
        }
        _ => None,
    }
}

/// Cached `socket -> local_port` map so `local_port()` avoids calling `getsockname()`
/// on every outbound UDP packet. Only non-zero ports are cached, and entries are removed
/// on `closesocket` (either via `detour_closesocket` here or `vlan::hooks::detour_closesocket`).
static LOCAL_PORTS: LazyLock<Mutex<HashMap<usize, u16>>> =
    LazyLock::new(|| Mutex::new("net.ipfwd.local_ports", HashMap::new()));

pub(crate) fn note_local_port(s: usize, port: u16) {
    if port != 0 {
        let mut m = crate::sys::lock(&LOCAL_PORTS);
        if m.len() >= 4096 && !m.contains_key(&s) {
            m.clear();
        }
        m.insert(s, port);
    }
}

pub(crate) fn forget_local_port(s: usize) {
    crate::sys::lock(&LOCAL_PORTS).remove(&s);
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_closesocket(s: usize) -> i32 {
        let rc = unsafe { CLOSESOCKET.get().unwrap().call(s) };
        forget_local_port(s);
        rc
    }
}

/// The socket's own port, binding it (as sending would) if it isn't bound yet.
unsafe fn local_port(s: usize, v6: bool) -> Option<u16> {
    if let Some(port) = crate::sys::lock(&LOCAL_PORTS).get(&s).copied() {
        return Some(port);
    }
    use windows_sys::Win32::Networking::WinSock::{SOCKADDR, bind, getsockname};
    let mut buf = [0u8; 28];
    let mut len = 28i32;
    if unsafe { getsockname(s, buf.as_mut_ptr().cast::<SOCKADDR>(), &mut len) } != 0 {
        let mut any = [0u8; 28];
        any[0..2].copy_from_slice(&(if v6 { AF_INET6 } else { AF_INET }).to_le_bytes());
        let n = if v6 { 28 } else { 16 };
        if unsafe { bind(s, any.as_ptr().cast::<SOCKADDR>(), n) } != 0 {
            return None;
        }
        len = 28;
        if unsafe { getsockname(s, buf.as_mut_ptr().cast::<SOCKADDR>(), &mut len) } != 0 {
            return None;
        }
    }
    let port = u16::from_be_bytes([buf[2], buf[3]]);
    note_local_port(s, port);
    Some(port)
}

/// Where a datagram to `to` really goes (`None`: unchanged).
unsafe fn udp_target(s: usize, to: *const u8, len: i32) -> Option<[u8; 28]> {
    let (dest, v6) = unsafe { parse(to, len) }?;
    crate::steam::gs::note_join_socket(*dest.ip(), dest.port());
    if !fwd::is_routable(*dest.ip()) {
        return None;
    }
    let f = forwarder_soon()?;
    let local = unsafe { local_port(s, v6) }?;
    let via = f.udp_dest(dest, local)?;
    unsafe { rewritten_addr(to, len, via, v6) }
}

/// The forwarder, for traffic to a stand-in address. It starts on a thread of its own
/// once the hooks are in (never inside a hooked call), so a game quick enough to reach a
/// stand-in first waits for it a moment (up to FWD_WAIT) instead of sending into
/// nowhere. Only traffic to a stand-in waits, and only once the hooks are armed.
fn forwarder_soon() -> Option<&'static Arc<Forwarder>> {
    const FWD_WAIT: std::time::Duration = std::time::Duration::from_secs(3);
    if let Some(f) = FWD.get() {
        return Some(f);
    }
    if !STARTING.load(Ordering::Relaxed) {
        return None;
    }
    let until = std::time::Instant::now() + FWD_WAIT;
    while std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(20));
        if let Some(f) = FWD.get() {
            return Some(f);
        }
    }
    None
}

/// The forwarder's start is under way (its thread is running).
static STARTING: AtomicBool = AtomicBool::new(false);

/// Where a connection to `to` really goes (`None`: unchanged).
unsafe fn tcp_target(to: *const u8, len: i32) -> Option<[u8; 28]> {
    let (dest, v6) = unsafe { parse(to, len) }?;
    crate::steam::gs::note_join_socket(*dest.ip(), dest.port());
    // Photon's wss:// servers end their TLS in this process (photon/wss.rs).
    if let Some(via) = crate::photon::wss::tcp_target(dest) {
        return Some(unsafe { rewritten(to, len, via, v6) });
    }
    if !fwd::is_routable(*dest.ip()) {
        return None;
    }
    let f = forwarder_soon()?;
    let via = f.tcp_dest(dest)?;
    log!("ipfwd: a connection to {dest} goes over peerparty");
    Some(unsafe { rewritten(to, len, via, v6) })
}

/// Shows a datagram from one of the forwarder's local sockets as from the peer, or
/// translates a local virtual LAN / slot-loopback sender back to what the game expects.
unsafe fn fix_from(s: usize, from: *mut u8, fromlen: *mut i32) {
    if from.is_null() || fromlen.is_null() {
        return;
    }
    if let Some(f) = FWD.get() {
        let len = unsafe { *fromlen };
        // A game socket bound to a LAN address gets its peers' datagrams from aliases on
        // that address, not loopback; an IPv6-only socket gets them from `[::1]`.
        if let Some((src, v6)) = unsafe { parse_addr(from, len) }
            && f.may_be_alias(src.ip())
            && let Some(peer) = f.udp_from(src)
        {
            unsafe { put(from, peer, v6, len) };
            return;
        }
    }
    if crate::net::vlan::active() {
        unsafe { crate::net::vlan::rewrite_inbound_addr(s, from, fromlen) };
    }
}

/// Shows a TCP connection accepted from the forwarder as coming from the peer's
/// synthetic address (keeping the ephemeral port so concurrent streams stay distinct),
/// or translates a local virtual LAN / slot-loopback peer.
unsafe fn fix_accepted_peer(s: usize, sa: *mut u8, salen: *mut i32) {
    if sa.is_null() || salen.is_null() {
        return;
    }
    if let Some(f) = FWD.get()
        && f.has_incoming_tcp()
    {
        let len = unsafe { *salen };
        if let Some((src, v6)) = unsafe { parse_addr(sa, len) }
            && let Some(peer) = f.forwarded_tcp_peer(src)
        {
            unsafe {
                put(
                    sa,
                    SocketAddrV4::new(f.display_address_of(peer), src.port()),
                    v6,
                    len,
                )
            };
            return;
        }
    }
    if crate::net::vlan::active() {
        unsafe { crate::net::vlan::rewrite_inbound_addr(s, sa, salen) };
    }
}

/// Shows `getpeername` as the peer's synthetic address: client-side redirected TCP/UDP
/// sockets report their original stand-in/virtual IP, server-side accepted TCP sockets
/// report the peer's display address, and local virtual LAN / slot-loopback sockets
/// reverse-translate their kernel loopback address.
unsafe fn fix_peer_name(s: usize, name: *mut u8, namelen: *mut i32) {
    if name.is_null() || namelen.is_null() {
        return;
    }
    if let Some(f) = FWD.get() {
        let len = unsafe { *namelen };
        if let Some((src, v6)) = unsafe { parse_addr(name, len) } {
            if unsafe { is_datagram(s) } {
                if f.may_be_alias(src.ip())
                    && let Some(dest) = f.udp_from(src)
                {
                    unsafe { put(name, dest, v6, len) };
                    return;
                }
            } else {
                if let std::net::SocketAddr::V4(v4) = src
                    && v4.ip().is_loopback()
                    && let Some(dest) = f.tcp_peer_dest_of(v4)
                {
                    unsafe { put(name, dest, v6, len) };
                    return;
                }
                if f.has_incoming_tcp()
                    && let Some(peer) = f.forwarded_tcp_peer(src)
                {
                    unsafe {
                        put(
                            name,
                            SocketAddrV4::new(f.display_address_of(peer), src.port()),
                            v6,
                            len,
                        )
                    };
                    return;
                }
            }
        }
    }
    if crate::net::vlan::active() {
        unsafe { crate::net::vlan::rewrite_inbound_addr(s, name, namelen) };
    }
}

/// Whether `s` is a datagram (UDP) socket.
unsafe fn is_datagram(s: usize) -> bool {
    use windows_sys::Win32::Networking::WinSock::{SO_TYPE, SOCK_DGRAM, SOL_SOCKET, getsockopt};
    let mut t = 0i32;
    let mut n = size_of::<i32>() as i32;
    unsafe {
        getsockopt(s, SOL_SOCKET, SO_TYPE, (&mut t as *mut i32).cast(), &mut n) == 0
            && t == SOCK_DGRAM
    }
}

/// Where a `connect` to `to` really goes: a UDP socket to the forwarder's local socket
/// for that peer and port, a TCP one to its stream listener (`None`: unchanged).
unsafe fn connect_target(s: usize, to: *const u8, len: i32) -> Option<[u8; 28]> {
    if unsafe { is_datagram(s) } {
        let via = unsafe { udp_target(s, to, len) };
        if via.is_some() {
            crate::log_throttled!(4, |n| log!(
                "ipfwd: a UDP socket connected to a stand-in goes over peerparty (n={n})"
            ));
        }
        return via;
    }
    unsafe { tcp_target(to, len) }
}

/// Outcome of deciding where a `connect` / `WSAConnect` / `ConnectEx` call should go.
#[derive(Debug, PartialEq, Eq)]
enum ConnectPlan {
    Pass,
    Rewrite([u8; 28]),
    Refuse(i32),
}

/// Applies virtual LAN rewriting (for game callers) and then PeerParty stand-in/virtual
/// LAN forwarding. PeerParty's own callers skip `vlan` rewriting (and mark their socket
/// as own) but still fall through to `ipfwd` so internal bridges such as the Photon
/// `wss://` proxy can dial `198.18.0.0/15` stand-ins in split-screen mode.
unsafe fn plan_connect_with(
    s: usize,
    name: *const u8,
    len: i32,
    vlan_active: bool,
    peerparty_caller: bool,
    tcp_only: bool,
    ipfwd_target: impl FnOnce() -> Option<[u8; 28]>,
) -> ConnectPlan {
    if vlan_active {
        if peerparty_caller {
            crate::net::vlan::note_own_socket(s);
        } else {
            let is_udp = !tcp_only && unsafe { is_datagram(s) };
            match unsafe { crate::net::vlan::rewrite_connect(s, name, len, is_udp) } {
                crate::net::vlan::ConnectAction::Pass => {}
                crate::net::vlan::ConnectAction::Rewrite(buf) => return ConnectPlan::Rewrite(buf),
                crate::net::vlan::ConnectAction::Refuse(err) => return ConnectPlan::Refuse(err),
            }
        }
    }
    match ipfwd_target() {
        Some(buf) => ConnectPlan::Rewrite(buf),
        None => ConnectPlan::Pass,
    }
}

/// Logs stand-in / Photon connect fallthroughs or unexpected failures while preserving
/// the thread's Winsock last error.
unsafe fn log_connect_diag(
    api: &str,
    s: usize,
    name: *const u8,
    len: i32,
    own: bool,
    plan: &str,
    rc: i32,
    err: i32,
) {
    let failed = rc != 0 && err != 10035 && err != WSA_IO_PENDING;
    if let Some((dest, v6)) = unsafe { parse(name, len) } {
        let ip = *dest.ip();
        let routable = fwd::is_routable(ip);
        let photon = crate::photon::gave(ip);
        if (routable && plan != "rewrite") || ((routable || photon) && failed) {
            let is_udp = unsafe { is_datagram(s) };
            let fwd_on = FWD.get().is_some();
            let show_ip = ip.is_loopback() || ip.is_private() || routable;
            let port = dest.port();
            crate::log::throttled_key(
                ("ipfwd diag", api, show_ip.then_some(ip), port, plan, err),
                4,
                |n| {
                    let shown_ip = if show_ip {
                        ip.to_string()
                    } else {
                        "<redacted>".to_string()
                    };
                    log!(
                        "ipfwd: diag {api} dest={shown_ip}:{port} v6={v6} udp={is_udp} own={own} fwd={fwd_on} plan={plan} rc={rc} wsa={err} (n={n})"
                    );
                },
            );
        }
    } else if !name.is_null() && len >= 4 && failed {
        let is_udp = unsafe { is_datagram(s) };
        let b = unsafe { std::slice::from_raw_parts(name, (len as usize).min(28)) };
        let family = u16::from_le_bytes([b[0], b[1]]);
        let port = u16::from_be_bytes([b[2], b[3]]);
        crate::log::throttled_key(
            ("ipfwd diag-unparsed", api, family, len, port, err),
            4,
            |n| {
                log!(
                    "ipfwd: diag {api} unparsed fam={family} len={len} port={port} udp={is_udp} own={own} rc={rc} wsa={err} (n={n})"
                );
            },
        );
    }
    if rc != 0 {
        unsafe { windows_sys::Win32::Networking::WinSock::WSASetLastError(err) };
    }
}

crate::sys::ffi::ffi_fn! {
    #[inline(never)]
    unsafe extern "system" fn detour_connect(s: usize, name: *const u8, len: i32) -> i32 {
        let real = CONNECT.get().unwrap();
        let vlan_active = crate::net::vlan::active();
        let own = vlan_active && crate::net::vlan::caller_is_peerparty();
        let (plan_tag, rc, err) = match unsafe { plan_connect_with(s, name, len, vlan_active, own, false, || connect_target(s, name, len)) } {
            ConnectPlan::Pass => {
                let rc = unsafe { real.call(s, name, len) };
                let err = if rc != 0 { unsafe { windows_sys::Win32::Networking::WinSock::WSAGetLastError() } } else { 0 };
                ("pass", rc, err)
            }
            ConnectPlan::Rewrite(buf) => {
                let rc = unsafe { real.call(s, buf.as_ptr(), len.min(ADDR_MAX)) };
                let err = if rc != 0 { unsafe { windows_sys::Win32::Networking::WinSock::WSAGetLastError() } } else { 0 };
                ("rewrite", rc, err)
            }
            ConnectPlan::Refuse(err) => ("refuse", -1, err),
        };
        unsafe { log_connect_diag("connect", s, name, len, own, plan_tag, rc, err) };
        rc
    }
}

crate::sys::ffi::ffi_fn! {
    #[inline(never)]
    unsafe extern "system" fn detour_wsaconnect(
        s: usize,
        name: *const u8,
        len: i32,
        caller: *mut u8,
        callee: *mut u8,
        sqos: *mut u8,
        gqos: *mut u8,
    ) -> i32 {
        let real = WSACONNECT.get().unwrap();
        let vlan_active = crate::net::vlan::active();
        let own = vlan_active && crate::net::vlan::caller_is_peerparty();
        let (plan_tag, rc, err) = match unsafe { plan_connect_with(s, name, len, vlan_active, own, false, || connect_target(s, name, len)) } {
            ConnectPlan::Pass => {
                let rc = unsafe { real.call(s, name, len, caller, callee, sqos, gqos) };
                let err = if rc != 0 { unsafe { windows_sys::Win32::Networking::WinSock::WSAGetLastError() } } else { 0 };
                ("pass", rc, err)
            }
            ConnectPlan::Rewrite(buf) => {
                let rc = unsafe { real.call(s, buf.as_ptr(), len.min(ADDR_MAX), caller, callee, sqos, gqos) };
                let err = if rc != 0 { unsafe { windows_sys::Win32::Networking::WinSock::WSAGetLastError() } } else { 0 };
                ("rewrite", rc, err)
            }
            ConnectPlan::Refuse(err) => ("refuse", -1, err),
        };
        unsafe { log_connect_diag("WSAConnect", s, name, len, own, plan_tag, rc, err) };
        rc
    }
}

crate::sys::ffi::ffi_fn! {
    #[inline(never)]
    unsafe extern "system" fn detour_sendto(s: usize, data: *const u8, n: i32, flags: i32, to: *const u8, len: i32) -> i32 {
        let real = SENDTO.get().unwrap();
        unsafe {
            dispatch_udp_send(
                s,
                to,
                len,
                UdpSendKind::Sync { len: n },
                |max, allow_empty| {
                    if allow_empty {
                        (n >= 0 && (!data.is_null() || n == 0)).then(|| {
                            if n == 0 { Vec::new() } else { std::slice::from_raw_parts(data, n as usize).to_vec() }
                        })
                    } else {
                        (n > 0 && !data.is_null() && (n as usize) <= max)
                            .then(|| std::slice::from_raw_parts(data, n as usize).to_vec())
                    }
                },
                |addr, alen, _, _, _| real.call(s, data, n, flags, addr, alen),
                || real.call(s, data, n, flags, to, len),
            )
        }
    }
}

crate::sys::ffi::ffi_fn! {
    #[inline(never)]
    unsafe extern "system" fn detour_wsasendto(
        s: usize,
        bufs: *const u8,
        count: u32,
        sent: *mut u32,
        flags: u32,
        to: *const u8,
        len: i32,
        ov: *mut u8,
        done: *mut u8,
    ) -> i32 {
        let real = WSASENDTO.get().unwrap();
        overlapped_reused(ov as usize);
        unsafe {
            dispatch_udp_send(
                s,
                to,
                len,
                UdpSendKind::Wsa { sent, ov, done },
                |max, allow_empty| {
                    if allow_empty { gather_wsabufs_any(bufs, count, max) } else { gather_wsabufs(bufs, count, max) }
                },
                |addr, alen, t_sent, t_ov, t_done| real.call(s, bufs, count, t_sent, flags, addr, alen, t_ov, t_done),
                || real.call(s, bufs, count, sent, flags, to, len, ov, done),
            )
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_recvfrom(s: usize, data: *mut u8, n: i32, flags: i32, from: *mut u8, fromlen: *mut i32) -> i32 {
        let r = unsafe { RECVFROM.get().unwrap().call(s, data, n, flags, from, fromlen) };
        if r >= 0 {
            unsafe { fix_from(s, from, fromlen) };
        }
        r
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_wsarecvfrom(
        s: usize,
        bufs: *const u8,
        count: u32,
        got: *mut u32,
        flags: *mut u32,
        from: *mut u8,
        fromlen: *mut i32,
        ov: *mut u8,
        done: *mut u8,
    ) -> i32 {
        let real = WSARECVFROM.get().unwrap();
        // Overlapped with a sender wanted: noted before the call, since another thread can
        // collect the completion before this one returns. A completion routine is swapped
        // for ours, which fixes the sender and then calls it (it runs even when the
        // receive completes at once).
        let track = !ov.is_null() && !from.is_null() && !fromlen.is_null() && (FWD.get().is_some() || crate::net::vlan::active());
        let mut routine = done;
        if track {
            let cap = unsafe { *fromlen };
            let orig = (!done.is_null()).then(|| unsafe { std::mem::transmute::<*mut u8, Completion>(done) });
            note_pending(ov as usize, Pending { socket: s, from: from as usize, cap, routine: orig, event: unsafe { ov_event(ov) } });
            if let Some(f) = orig {
                crate::sys::lock(&ROUTINES).insert(ov as usize, f);
                routine = completion_shim as *const () as *mut u8;
            }
        }
        let r = unsafe { real.call(s, bufs, count, got, flags, from, fromlen, ov, routine) };
        let err = unsafe { windows_sys::Win32::Networking::WinSock::WSAGetLastError() };
        // 0: it completed now and `from` is filled in (even when overlapped). For a
        // tracked overlapped call, claim `ov` from `PENDING` first so we never race with
        // an IOCP thread that already completed it and returned `from` to the game.
        if r == 0 {
            if !track || take_pending(ov as usize).is_some() {
                unsafe { fix_from(s, from, fromlen) };
            }
        } else if track && err != WSA_IO_PENDING {
            // Failed at once: nothing completes later and no routine runs for it.
            take_pending(ov as usize);
            if routine != done {
                crate::sys::lock(&ROUTINES).remove(&(ov as usize));
            }
        }
        if r != 0 {
            unsafe { windows_sys::Win32::Networking::WinSock::WSASetLastError(err) };
        }
        r
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_accept(s: usize, addr: *mut u8, addrlen: *mut i32) -> usize {
        let r = unsafe { ACCEPT.get().unwrap().call(s, addr, addrlen) };
        if r != INVALID_SOCKET {
            unsafe { fix_accepted_peer(r, addr, addrlen) };
        }
        r
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_wsaaccept(
        s: usize,
        addr: *mut u8,
        addrlen: *mut i32,
        cond: *const u8,
        data: usize,
    ) -> usize {
        let r = unsafe { WSAACCEPT.get().unwrap().call(s, addr, addrlen, cond, data) };
        if r != INVALID_SOCKET {
            unsafe { fix_accepted_peer(r, addr, addrlen) };
        }
        r
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_getpeername(s: usize, name: *mut u8, namelen: *mut i32) -> i32 {
        let r = unsafe { GETPEERNAME.get().unwrap().call(s, name, namelen) };
        if r == 0 {
            unsafe { fix_peer_name(s, name, namelen) };
        }
        r
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_getacceptexsockaddrs(
        buf: *mut u8,
        recv_len: u32,
        local_len: u32,
        remote_len: u32,
        local_sa: *mut *mut u8,
        local_sa_len: *mut i32,
        remote_sa: *mut *mut u8,
        remote_sa_len: *mut i32,
    ) {
        let real = unsafe { std::mem::transmute::<usize, GetAcceptExSockaddrs>(*REAL_GETACCEPTEXSOCKADDRS.get().unwrap()) };
        unsafe { real(buf, recv_len, local_len, remote_len, local_sa, local_sa_len, remote_sa, remote_sa_len) };
        if crate::net::vlan::active() && !local_sa.is_null() && !local_sa_len.is_null() {
            let sa = unsafe { *local_sa };
            if !sa.is_null() {
                unsafe { crate::net::vlan::rewrite_local_addr(INVALID_SOCKET, sa, local_sa_len) };
            }
        }
        if !remote_sa.is_null() && !remote_sa_len.is_null() {
            let sa = unsafe { *remote_sa };
            if !sa.is_null() {
                unsafe { fix_accepted_peer(INVALID_SOCKET, sa, remote_sa_len) };
            }
        }
    }
}

/// The game's completion routines for receives our shim stands in for, by OVERLAPPED.
/// Apart from PENDING: a receive can be collected first some other way (the game asks
/// WSAGetOverlappedResult while its routine is still to run), and the routine must
/// still be found when ours runs. Only the shim (or a receive that failed at once)
/// takes one out.
static ROUTINES: LazyLock<Mutex<HashMap<usize, Completion>>> =
    LazyLock::new(|| Mutex::new("net.ipfwd.routines", HashMap::new()));

const PAGE_SIZE: usize = 4096;
const PAGE_MASK: usize = !(PAGE_SIZE - 1);
const PAGE_CACHE_SLOTS: usize = 8;
/// Short TTL for recently-validated 4 KiB pages on the overlapped completion hot path.
/// Steady-state ring-buffer / socket-pool `from` addresses skip per-packet `VirtualQuery`
/// transitions once promoted, while one-shot buffers and page-crossing spans always probe.
const PAGE_CACHE_TTL: std::time::Duration = std::time::Duration::from_millis(50);

#[derive(Clone, Copy)]
struct PageCacheSlot {
    page: usize,
    validated_at: Option<std::time::Instant>,
    promoted: bool,
}

struct ReadablePageCache {
    slots: [PageCacheSlot; PAGE_CACHE_SLOTS],
    next: usize,
}

impl ReadablePageCache {
    const fn new() -> Self {
        Self {
            slots: [PageCacheSlot {
                page: 0,
                validated_at: None,
                promoted: false,
            }; PAGE_CACHE_SLOTS],
            next: 0,
        }
    }

    fn is_readable(
        &mut self,
        addr: usize,
        len: usize,
        now: std::time::Instant,
        probe: impl FnOnce(usize, usize) -> bool,
    ) -> bool {
        if len == 0 || addr < 0x1_0000 {
            return false;
        }
        let Some(end_inclusive) = addr.checked_add(len - 1) else {
            return false;
        };
        let page = addr & PAGE_MASK;
        if (end_inclusive & PAGE_MASK) != page {
            return probe(addr, len);
        }
        if let Some(slot) = self.slots.iter_mut().find(|s| s.page == page) {
            if slot.promoted
                && slot
                    .validated_at
                    .is_some_and(|t| now.saturating_duration_since(t) < PAGE_CACHE_TTL)
            {
                return true;
            }
            if probe(addr, len) {
                slot.promoted = true;
                slot.validated_at = Some(now);
                return true;
            }
            slot.page = 0;
            slot.validated_at = None;
            slot.promoted = false;
            return false;
        }
        if !probe(addr, len) {
            return false;
        }
        let idx = self.next;
        self.next = (self.next + 1) % PAGE_CACHE_SLOTS;
        self.slots[idx] = PageCacheSlot {
            page,
            validated_at: Some(now),
            promoted: false,
        };
        true
    }
}

thread_local! {
    static FROM_PAGE_CACHE: std::cell::RefCell<ReadablePageCache> =
        const { std::cell::RefCell::new(ReadablePageCache::new()) };
}

fn from_readable(addr: usize, len: usize) -> bool {
    FROM_PAGE_CACHE.with(|cache| {
        if let Ok(mut c) = cache.try_borrow_mut() {
            c.is_readable(
                addr,
                len,
                std::time::Instant::now(),
                crate::sys::read::readable,
            )
        } else {
            crate::sys::read::readable(addr, len)
        }
    })
}

fn note_pending(ov: usize, p: Pending) {
    let mut t = crate::sys::lock(&PENDING);
    if t.map.len() >= MAX_PENDING && !t.map.contains_key(&ov) {
        log!(
            "ipfwd: {MAX_PENDING} overlapped receives never collected through a hooked call; forgetting them"
        );
        // Not the ones with a completion routine: ours has to find the game's to call.
        t.retain_routines();
    }
    t.insert(ov, p);
}

fn take_pending(ov: usize) -> Option<Pending> {
    if ov == 0 || !ANY_PENDING.load(Ordering::Relaxed) {
        return None;
    }
    crate::sys::lock(&PENDING).remove(ov)
}

fn take_pending_on(s: usize, ov: usize) -> Option<Pending> {
    if ov == 0 || !ANY_PENDING.load(Ordering::Relaxed) {
        return None;
    }
    let mut t = crate::sys::lock(&PENDING);
    if t.map.get(&ov).is_some_and(|p| p.socket == s) {
        t.remove(ov)
    } else {
        None
    }
}

/// An OVERLAPPED starts another operation: a receive noted for it was collected some
/// way we didn't see, and is forgotten (one with a routine of ours ran it already).
fn overlapped_reused(ov: usize) {
    if ov != 0 && ANY_PENDING.load(Ordering::Relaxed) {
        let mut t = crate::sys::lock(&PENDING);
        if t.map.get(&ov).is_some_and(|p| p.routine.is_none()) {
            t.remove(ov);
        }
    }
}

fn finish_pending(p: Pending, ok: bool, fix: impl FnOnce(usize, *mut u8, *mut i32)) -> Pending {
    // fix_from checks the buffer still holds one of the forwarder's loopback aliases
    // or a virtual LAN backing address, so one the game has reused since is left alone;
    // one no longer there isn't read.
    if ok && p.cap > 0 && from_readable(p.from, p.cap as usize) {
        let mut len = p.cap;
        fix(p.socket, p.from as *mut u8, &mut len);
    }
    p
}

/// An overlapped receive finished (`ok`: successfully): its sender is fixed.
fn completed(ov: usize, ok: bool) -> Option<Pending> {
    completed_with(ov, ok, |s, from, fromlen| unsafe {
        fix_from(s, from, fromlen)
    })
}

fn completed_with(
    ov: usize,
    ok: bool,
    fix: impl FnOnce(usize, *mut u8, *mut i32),
) -> Option<Pending> {
    let p = take_pending(ov)?;
    Some(finish_pending(p, ok, fix))
}

/// A completion on socket `s`: only a receive noted on that socket is taken.
fn completed_on(s: usize, ov: usize, ok: bool) -> Option<Pending> {
    let p = take_pending_on(s, ov)?;
    Some(finish_pending(p, ok, |sock, from, fromlen| unsafe {
        fix_from(sock, from, fromlen)
    }))
}

/// GetOverlappedResult(Ex) returned `ok` (padblock's detours call this): a receive
/// that finished has its sender fixed. The thread's last error is kept.
pub fn overlapped_result(ov: usize, ok: bool) {
    if ov == 0 || !ANY_PENDING.load(Ordering::Relaxed) {
        return;
    }
    let err = unsafe { windows_sys::Win32::Foundation::GetLastError() };
    // ERROR_IO_INCOMPLETE: still running; anything else that failed is done.
    if ok || err != WSA_IO_INCOMPLETE as u32 {
        completed(ov, ok);
    }
    unsafe { windows_sys::Win32::Foundation::SetLastError(err) };
}

/// A socket (or a pipe: GetFileType can't tell them apart). The thread's last error
/// is kept.
fn socket_like(h: usize) -> bool {
    use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType};
    let err = unsafe { windows_sys::Win32::Foundation::GetLastError() };
    let pipe = h != 0 && h != usize::MAX && unsafe { GetFileType(h as _) } == FILE_TYPE_PIPE;
    unsafe { windows_sys::Win32::Foundation::SetLastError(err) };
    pipe
}

crate::sys::ffi::ffi_fn! {
    /// CreateThreadpoolIo for a socket: the callback is wrapped, so a receive that
    /// completes through it has its sender fixed first. The wrapper (two words) lives as
    /// long as the process: the pool may still call it after CloseThreadpoolIo returns.
    unsafe extern "system" fn detour_create_tp_io(file: usize, callback: usize, context: usize, env: usize) -> usize {
        unsafe { wrap_tp_io(CREATE_TP_IO.get().unwrap(), file, callback, context, env) }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_create_tp_io_k32(file: usize, callback: usize, context: usize, env: usize) -> usize {
        unsafe { wrap_tp_io(CREATE_TP_IO_K32.get().unwrap(), file, callback, context, env) }
    }
}

fn should_wrap_io(callback: usize, active: bool, is_socket: impl FnOnce() -> bool) -> bool {
    callback != 0 && active && is_socket()
}

unsafe fn wrap_tp_io(
    real: &GenericDetour<CreateTpIo>,
    file: usize,
    callback: usize,
    context: usize,
    env: usize,
) -> usize {
    if !should_wrap_io(
        callback,
        FWD.get().is_some() || crate::net::vlan::active(),
        || socket_like(file),
    ) {
        return unsafe { real.call(file, callback, context, env) };
    }
    let callback = unsafe { std::mem::transmute::<usize, TpIoCallback>(callback) };
    let wrap = Box::into_raw(Box::new(TpWrap { callback, context }));
    let io = unsafe { real.call(file, tp_io_shim as *const () as usize, wrap as usize, env) };
    if io == 0 {
        // Not made: nothing will call it.
        drop(unsafe { Box::from_raw(wrap) });
    }
    io
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn tp_io_shim(instance: usize, context: usize, ov: *mut u8, result: u32, bytes: usize, io: usize) {
        let w = unsafe { &*(context as *const TpWrap) };
        completed(ov as usize, result == 0);
        unsafe { (w.callback)(instance, w.context, ov, result, bytes, io) };
    }
}

crate::sys::ffi::ffi_fn! {
    /// BindIoCompletionCallback for a socket: its routine goes behind ours (see
    /// BIND_ROUTINE).
    unsafe extern "system" fn detour_bind_io(file: usize, routine: usize, flags: u32) -> i32 {
        let real = BIND_IO.get().unwrap();
        if !should_wrap_io(routine, FWD.get().is_some() || crate::net::vlan::active(), || socket_like(file)) {
            return unsafe { real.call(file, routine, flags) };
        }
        if *BIND_ROUTINE.get_or_init(|| routine) != routine {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Ordering::Relaxed) {
                log!("ipfwd: BindIoCompletionCallback with a second routine: its receives keep a loopback sender");
            }
            return unsafe { real.call(file, routine, flags) };
        }
        unsafe { real.call(file, bind_shim as *const () as usize, flags) }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn bind_shim(err: u32, bytes: u32, ov: *mut u8) {
        completed(ov as usize, err == 0);
        let f = unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(u32, u32, *mut u8)>(*BIND_ROUTINE.get().unwrap()) };
        unsafe { f(err, bytes, ov) };
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn completion_shim(err: u32, bytes: u32, ov: *mut u8, flags: u32) {
        // The sender, unless another way of collecting it fixed it already.
        completed(ov as usize, err == 0);
        let f = crate::sys::lock(&ROUTINES).remove(&(ov as usize));
        if let Some(f) = f {
            unsafe { f(err, bytes, ov, flags) };
        }
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_getqueued(port: usize, bytes: *mut u32, key: *mut usize, ov: *mut *mut u8, ms: u32) -> i32 {
        let r = unsafe { GETQUEUED.get().unwrap().call(port, bytes, key, ov, ms) };
        if ANY_PENDING.load(Ordering::Relaxed) && !ov.is_null() {
            let o = unsafe { *ov };
            if !o.is_null() {
                let err = unsafe { windows_sys::Win32::Foundation::GetLastError() };
                completed(o as usize, r != 0);
                unsafe { windows_sys::Win32::Foundation::SetLastError(err) };
            }
        }
        r
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_getqueued_ex(
        port: usize,
        entries: *mut OverlappedEntry,
        count: u32,
        removed: *mut u32,
        ms: u32,
        alertable: i32,
    ) -> i32 {
        let r = unsafe { GETQUEUED_EX.get().unwrap().call(port, entries, count, removed, ms, alertable) };
        if r != 0 && ANY_PENDING.load(Ordering::Relaxed) && !entries.is_null() && !removed.is_null() {
            let err = unsafe { windows_sys::Win32::Foundation::GetLastError() };
            let n = unsafe { *removed }.min(count) as usize;
            for e in unsafe { std::slice::from_raw_parts(entries, n) } {
                // Internal holds the NTSTATUS: below 0x8000_0000 is success.
                completed(e.ov as usize, (e.internal as u32) < 0x8000_0000);
            }
            unsafe { windows_sys::Win32::Foundation::SetLastError(err) };
        }
        r
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn detour_wsagetresult(s: usize, ov: *mut u8, bytes: *mut u32, wait: i32, flags: *mut u32) -> i32 {
        let r = unsafe { WSAGETRESULT.get().unwrap().call(s, ov, bytes, wait, flags) };
        if ANY_PENDING.load(Ordering::Relaxed) {
            if r != 0 {
                completed_on(s, ov as usize, true);
            } else {
                let err = unsafe { windows_sys::Win32::Networking::WinSock::WSAGetLastError() };
                // Still running: keep waiting. Anything else: it failed.
                if err != WSA_IO_INCOMPLETE {
                    completed_on(s, ov as usize, false);
                }
                unsafe { windows_sys::Win32::Networking::WinSock::WSASetLastError(err) };
            }
        }
        r
    }
}

crate::sys::ffi::ffi_fn! {
    /// WSAIoctl hands out ConnectEx: ours goes out instead, so its address is redirected
    /// like connect's.
    #[inline(never)]
    unsafe extern "system" fn detour_wsaioctl(
        s: usize,
        code: u32,
        inbuf: *const u8,
        inlen: u32,
        outbuf: *mut u8,
        outlen: u32,
        returned: *mut u32,
        ov: *mut u8,
        done: *mut u8,
    ) -> i32 {
        let r = unsafe { WSAIOCTL.get().unwrap().call(s, code, inbuf, inlen, outbuf, outlen, returned, ov, done) };
        if r == 0 && crate::net::vlan::active() && !crate::net::vlan::caller_is_peerparty() {
            unsafe { crate::net::vlan::fix_interface_list(code, outbuf, returned) };
        }
        if r == 0
            && code == SIO_GET_EXTENSION_FUNCTION_POINTER
            && !inbuf.is_null()
            && inlen >= 16
            && !outbuf.is_null()
            && outlen as usize >= std::mem::size_of::<usize>()
            && unsafe { std::slice::from_raw_parts(inbuf, 16) } == WSAID_CONNECTEX
        {
            let real = unsafe { std::ptr::read_unaligned(outbuf.cast::<usize>()) };
            // Another provider's ConnectEx (rare: a layered provider on some sockets) is
            // left as it is; ours can only stand in for one.
            if real != 0 && real != detour_connectex as *const () as usize && *REAL_CONNECTEX.get_or_init(|| real) == real {
                unsafe { std::ptr::write_unaligned(outbuf.cast::<usize>(), detour_connectex as *const () as usize) };
            }
        }
        // WSARecvMsg and WSASendMsg the same way.
        if r == 0 && code == SIO_GET_EXTENSION_FUNCTION_POINTER && !inbuf.is_null() && inlen >= 16 && !outbuf.is_null() && outlen as usize >= size_of::<usize>() {
            let id = unsafe { std::slice::from_raw_parts(inbuf, 16) };
            let (slot, ours) = if id == WSAID_WSARECVMSG {
                (&REAL_RECVMSG, detour_recvmsg as *const () as usize)
            } else if id == WSAID_WSASENDMSG {
                (&REAL_SENDMSG, detour_sendmsg as *const () as usize)
            } else if id == WSAID_GETACCEPTEXSOCKADDRS {
                (&REAL_GETACCEPTEXSOCKADDRS, detour_getacceptexsockaddrs as *const () as usize)
            } else {
                return r;
            };
            let real = unsafe { std::ptr::read_unaligned(outbuf.cast::<usize>()) };
            if real != 0 && real != ours && *slot.get_or_init(|| real) == real {
                unsafe { std::ptr::write_unaligned(outbuf.cast::<usize>(), ours) };
            }
        }
        r
    }
}

crate::sys::ffi::ffi_fn! {
    #[inline(never)]
    unsafe extern "system" fn detour_connectex(
        s: usize,
        name: *const u8,
        len: i32,
        send: *const u8,
        send_len: u32,
        sent: *mut u32,
        ov: *mut u8,
    ) -> i32 {
        let real = unsafe { std::mem::transmute::<usize, ConnectEx>(*REAL_CONNECTEX.get().unwrap()) };
        overlapped_reused(ov as usize);
        let vlan_active = crate::net::vlan::active();
        let own = vlan_active && crate::net::vlan::caller_is_peerparty();
        match unsafe { plan_connect_with(s, name, len, vlan_active, own, true, || tcp_target(name, len)) } {
            ConnectPlan::Pass => unsafe { real(s, name, len, send, send_len, sent, ov) },
            ConnectPlan::Rewrite(buf) => unsafe { real(s, buf.as_ptr(), len.min(ADDR_MAX), send, send_len, sent, ov) },
            ConnectPlan::Refuse(err) => {
                unsafe { windows_sys::Win32::Networking::WinSock::WSASetLastError(err) };
                0
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "system" fn routine(_: u32, _: u32, _: *mut u8, _: u32) {}

    /// The tests that use PENDING run one at a time (one of them clears it).
    static SERIAL: peerparty_core::sync::Mutex<()> = peerparty_core::sync::Mutex::new(());

    #[test]
    fn overlapped_receives_are_tracked_until_collected() {
        let _one = crate::sys::lock(&SERIAL);
        let plain = Pending {
            socket: 5,
            from: 0x1000,
            cap: 16,
            routine: None,
            event: 0,
        };
        let with_routine = Pending {
            socket: 5,
            from: 0x2000,
            cap: 16,
            routine: Some(routine),
            event: 0,
        };
        note_pending(1, plain);
        note_pending(2, with_routine);
        assert!(ANY_PENDING.load(Ordering::Relaxed));
        // Collected once; a second completion of the same OVERLAPPED isn't ours.
        assert_eq!(completed(1, false).map(|p| p.from), Some(0x1000));
        assert!(completed(1, true).is_none());
        // Overflowing forgets the plain ones, never one whose routine we stand in for.
        for ov in 100..100 + MAX_PENDING {
            note_pending(ov, plain);
        }
        note_pending(9, plain);
        assert!(take_pending(2).is_some_and(|p| p.routine.is_some()));
        assert!(take_pending(100).is_none());
        assert!(take_pending(9).is_some());
        assert!(take_pending(100 + MAX_PENDING - 1).is_some());
        crate::sys::lock(&PENDING).clear();

        // Left behind (collected unseen), then the OVERLAPPED reused: forgotten, unless
        // a routine of ours still has to run.
        note_pending(3, plain);
        note_pending(4, with_routine);
        overlapped_reused(3);
        overlapped_reused(4);
        assert!(take_pending(3).is_none());
        assert!(take_pending(4).is_some());
        // A completion naming another socket isn't this receive's.
        note_pending(6, plain);
        assert!(completed_on(7, 6, true).is_none());
        assert!(completed_on(5, 6, false).is_some());
        // A sender buffer no longer there isn't read (address 0x1000 is never mapped).
        note_pending(8, plain);
        assert!(completed(8, true).is_some());
        crate::sys::lock(&PENDING).clear();
    }

    /// A receive the game collects by waiting on its OVERLAPPED's event is taken once the
    /// wait says that event is set and the OVERLAPPED says it finished.
    #[test]
    fn a_receive_waited_for_by_its_event_is_collected() {
        let _one = crate::sys::lock(&SERIAL);
        let mut ov = vec![0usize; 8];
        ov[0] = STATUS_PENDING;
        ov[OV_EVENT / size_of::<usize>()] = 0x1234;
        let at = ov.as_mut_ptr() as usize;
        assert_eq!(unsafe { ov_event(at as *mut u8) }, 0x1234);
        let from = [0u8; 16];
        note_pending(
            at,
            Pending {
                socket: 5,
                from: from.as_ptr() as usize,
                cap: 16,
                routine: None,
                event: 0x1234,
            },
        );
        assert_eq!(EVENT_PENDING.load(Ordering::Relaxed), 1);
        completed_by_events(&[0x1234]);
        assert!(
            crate::sys::lock(&PENDING).map.contains_key(&at),
            "still running"
        );
        ov[0] = 0;
        completed_by_events(&[0x9999]);
        assert!(
            crate::sys::lock(&PENDING).map.contains_key(&at),
            "another event"
        );
        completed_by_events(&[0x1234]);
        assert!(
            !crate::sys::lock(&PENDING).map.contains_key(&at),
            "finished and waited for"
        );
        let hs = [7usize, 8, 9];
        assert_eq!(unsafe { signalled(1, 3, hs.as_ptr(), false) }, [8]);
        assert_eq!(unsafe { signalled(0, 3, hs.as_ptr(), true) }, [7, 8, 9]);
        assert!(
            unsafe { signalled(258, 3, hs.as_ptr(), false) }.is_empty(),
            "WAIT_TIMEOUT"
        );
        assert_eq!(
            EVENT_PENDING.load(Ordering::Relaxed),
            0,
            "counted out again"
        );
    }

    #[test]
    fn addresses_parse_and_rewrite_in_their_own_family() {
        let mut v4 = [0u8; 16];
        v4[0..2].copy_from_slice(&AF_INET.to_le_bytes());
        v4[2..4].copy_from_slice(&7777u16.to_be_bytes());
        v4[4..8].copy_from_slice(&[198, 18, 3, 4]);
        let (a, v6) = unsafe { parse(v4.as_ptr(), 16) }.unwrap();
        assert_eq!(
            (a, v6),
            (SocketAddrV4::new(Ipv4Addr::new(198, 18, 3, 4), 7777), false)
        );
        let to = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 50000);
        let b = unsafe { rewritten(v4.as_ptr(), 16, to, false) };
        assert_eq!(unsafe { parse(b.as_ptr(), 16) }, Some((to, false)));

        let mut v6 = [0u8; 28];
        v6[0..2].copy_from_slice(&AF_INET6.to_le_bytes());
        v6[2..4].copy_from_slice(&7777u16.to_be_bytes());
        v6[8..24].copy_from_slice(&Ipv4Addr::new(198, 19, 1, 2).to_ipv6_mapped().octets());
        assert_eq!(
            unsafe { parse(v6.as_ptr(), 28) },
            Some((SocketAddrV4::new(Ipv4Addr::new(198, 19, 1, 2), 7777), true))
        );
        let b = unsafe { rewritten(v6.as_ptr(), 28, to, true) };
        assert_eq!(unsafe { parse(b.as_ptr(), 28) }, Some((to, true)));
        assert_eq!(&b[0..2], &AF_INET6.to_le_bytes());

        // A real IPv6 address, a short buffer and null are left alone.
        let mut real6 = v6;
        real6[8..24].copy_from_slice(&std::net::Ipv6Addr::LOCALHOST.octets());
        assert_eq!(unsafe { parse(real6.as_ptr(), 28) }, None);
        assert_eq!(unsafe { parse(v4.as_ptr(), 8) }, None);
        assert_eq!(unsafe { parse(std::ptr::null(), 16) }, None);
    }

    #[test]
    fn parse_addr_and_rewritten_addr_handle_ipv6_loopback() {
        let mut v6 = [0u8; 28];
        v6[0..2].copy_from_slice(&AF_INET6.to_le_bytes());
        v6[2..4].copy_from_slice(&4567u16.to_be_bytes());
        v6[8..24].copy_from_slice(&std::net::Ipv6Addr::LOCALHOST.octets());
        let parsed = unsafe { parse_addr(v6.as_ptr(), 28) };
        assert_eq!(
            parsed,
            Some((
                std::net::SocketAddr::V6(std::net::SocketAddrV6::new(
                    std::net::Ipv6Addr::LOCALHOST,
                    4567,
                    0,
                    0
                )),
                true
            ))
        );
        let target = std::net::SocketAddr::V6(std::net::SocketAddrV6::new(
            std::net::Ipv6Addr::LOCALHOST,
            54321,
            0,
            0,
        ));
        let out = unsafe { rewritten_addr(v6.as_ptr(), 28, target, true) }.unwrap();
        assert_eq!(
            unsafe { parse_addr(out.as_ptr(), 28) },
            Some((target, true))
        );
    }

    #[test]
    fn gather_wsabufs_combines_slices_and_enforces_limit() {
        let a = b"hello ";
        let b = b"world";
        let bufs = [
            WsaBuf {
                len: a.len() as u32,
                buf: a.as_ptr(),
            },
            WsaBuf {
                len: 0,
                buf: std::ptr::null(),
            },
            WsaBuf {
                len: b.len() as u32,
                buf: b.as_ptr(),
            },
        ];
        let got = unsafe { gather_wsabufs(bufs.as_ptr().cast(), 3, 64) };
        assert_eq!(got.as_deref(), Some(&b"hello world"[..]));
        assert!(unsafe { gather_wsabufs(bufs.as_ptr().cast(), 3, 5) }.is_none());
    }

    #[test]
    fn peerparty_connect_in_vlan_mode_still_reaches_ipfwd_target() {
        let fake_sock = 0x7FFF_0099usize;
        let mut stand_in = [0u8; 16];
        stand_in[0..2].copy_from_slice(&AF_INET.to_le_bytes());
        stand_in[2..4].copy_from_slice(&9093u16.to_be_bytes());
        stand_in[4..8].copy_from_slice(&[198, 19, 1, 2]);
        let fwd_listener = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 54321);
        let expected = unsafe { rewritten(stand_in.as_ptr(), 16, fwd_listener, false) };

        // In split-screen (vlan active), a PeerParty caller dialing a 198.18/15 stand-in
        // (such as Photon's wss:// proxy) must still mark the socket as own AND reach the
        // ipfwd target resolver instead of returning early before connect_target/tcp_target.
        let plan = unsafe {
            plan_connect_with(fake_sock, stand_in.as_ptr(), 16, true, true, true, || {
                Some(expected)
            })
        };
        assert_eq!(plan, ConnectPlan::Rewrite(expected));
        assert!(crate::net::vlan::is_own_socket(fake_sock));

        // PeerParty's own non-stand-in TCP connections (LAN/loopback/internet) pass through
        // untouched because tcp_target returns None for non-routable addresses.
        let mut lan = [0u8; 16];
        lan[0..2].copy_from_slice(&AF_INET.to_le_bytes());
        lan[2..4].copy_from_slice(&9093u16.to_be_bytes());
        lan[4..8].copy_from_slice(&[192, 168, 1, 50]);
        let pass = unsafe {
            plan_connect_with(fake_sock, lan.as_ptr(), 16, true, true, true, || {
                tcp_target(lan.as_ptr(), 16)
            })
        };
        assert_eq!(pass, ConnectPlan::Pass);

        crate::net::vlan::clear_own_socket(fake_sock);
    }

    #[test]
    fn io_completion_wrapping_engages_for_vlan_only_mode() {
        let mut probed = false;
        assert!(!should_wrap_io(0, true, || {
            probed = true;
            true
        }));
        assert!(!should_wrap_io(0x1234, false, || {
            probed = true;
            true
        }));
        assert!(
            !probed,
            "should not probe handle type when callback is null or inactive"
        );

        assert!(should_wrap_io(0x1234, true, || true));
        assert!(!should_wrap_io(0x1234, true, || false));
    }

    #[test]
    fn completed_invokes_fixer_even_without_forwarder() {
        let _one = crate::sys::lock(&SERIAL);
        assert!(FWD.get().is_none());

        let mut from = [0u8; 16];
        from[0..2].copy_from_slice(&AF_INET.to_le_bytes());
        from[2..4].copy_from_slice(&7777u16.to_be_bytes());
        from[4..8].copy_from_slice(&[127, 0, 0, 1]);

        let mut fixed = None;
        note_pending(
            11,
            Pending {
                socket: 42,
                from: from.as_mut_ptr() as usize,
                cap: 16,
                routine: None,
                event: 0,
            },
        );
        assert!(
            completed_with(11, true, |s, ptr, len| {
                fixed = Some((s, ptr as usize, unsafe { *len }));
            })
            .is_some()
        );
        assert_eq!(fixed, Some((42, from.as_ptr() as usize, 16)));

        let mut fixed_on_err = false;
        note_pending(
            12,
            Pending {
                socket: 42,
                from: from.as_mut_ptr() as usize,
                cap: 16,
                routine: None,
                event: 0,
            },
        );
        assert!(
            completed_with(12, false, |_, _, _| {
                fixed_on_err = true;
            })
            .is_some()
        );
        assert!(!fixed_on_err);

        // Calling completed() directly when FWD is None leaves the address untouched and does not panic.
        note_pending(
            13,
            Pending {
                socket: 42,
                from: from.as_mut_ptr() as usize,
                cap: 16,
                routine: None,
                event: 0,
            },
        );
        assert!(completed(13, true).is_some());
    }

    #[test]
    fn event_mask_bucket_refcounts_handle_collisions_and_replacements() {
        let _one = crate::sys::lock(&SERIAL);
        crate::sys::lock(&PENDING).clear();

        let h1 = 0x100usize;
        let b1 = event_bit_index(h1);
        let mut h2 = 0usize;
        let mut h3 = 0usize;
        for cand in 0x101usize..0x2000 {
            let idx = event_bit_index(cand);
            if h2 == 0 && idx == b1 {
                h2 = cand;
            } else if h3 == 0 && idx != b1 {
                h3 = cand;
            }
            if h2 != 0 && h3 != 0 {
                break;
            }
        }
        assert_ne!(h2, 0);
        assert_ne!(h3, 0);
        assert_eq!(event_bit_index(h1), event_bit_index(h2));
        assert_ne!(event_bit_index(h1), event_bit_index(h3));

        let make = |event| Pending {
            socket: 5,
            from: 0x1000,
            cap: 16,
            routine: None,
            event,
        };

        note_pending(1, make(h1));
        assert_eq!(EVENT_PENDING.load(Ordering::Relaxed), 1);
        assert_eq!(EVENT_MASK.load(Ordering::Acquire), event_bit(h1));
        assert!(handles_may_match(&[h1]));
        assert!(handles_may_match(&[h2]));
        assert!(!handles_may_match(&[h3]));

        // Second handle colliding on the same bit increments the bucket refcount.
        note_pending(2, make(h2));
        assert_eq!(EVENT_PENDING.load(Ordering::Relaxed), 2);
        assert_eq!(EVENT_MASK.load(Ordering::Acquire), event_bit(h1));
        assert_eq!(crate::sys::lock(&PENDING).event_buckets[b1], 2);

        // Distinct bit sets its own bucket.
        note_pending(3, make(h3));
        assert_eq!(EVENT_PENDING.load(Ordering::Relaxed), 3);
        assert_eq!(
            EVENT_MASK.load(Ordering::Acquire),
            event_bit(h1) | event_bit(h3)
        );

        // Removing h1 must keep the shared bit set because h2 is still pending.
        assert!(take_pending(1).is_some());
        assert_eq!(EVENT_PENDING.load(Ordering::Relaxed), 2);
        assert_eq!(crate::sys::lock(&PENDING).event_buckets[b1], 1);
        assert_eq!(
            EVENT_MASK.load(Ordering::Acquire),
            event_bit(h1) | event_bit(h3)
        );
        assert!(handles_may_match(&[h2]));

        // Replacing ov=2's event from h2 -> h3 drops b1 to 0 and clears its bit.
        note_pending(2, make(h3));
        assert_eq!(EVENT_PENDING.load(Ordering::Relaxed), 2);
        assert_eq!(crate::sys::lock(&PENDING).event_buckets[b1], 0);
        assert_eq!(
            crate::sys::lock(&PENDING).event_buckets[event_bit_index(h3)],
            2
        );
        assert_eq!(EVENT_MASK.load(Ordering::Acquire), event_bit(h3));
        assert!(!handles_may_match(&[h1]));
        assert!(handles_may_match(&[h3]));

        assert!(take_pending(2).is_some());
        assert_eq!(EVENT_PENDING.load(Ordering::Relaxed), 1);
        assert_eq!(EVENT_MASK.load(Ordering::Acquire), event_bit(h3));

        assert!(take_pending(3).is_some());
        assert_eq!(EVENT_PENDING.load(Ordering::Relaxed), 0);
        assert_eq!(EVENT_MASK.load(Ordering::Acquire), 0);
        assert!(!ANY_PENDING.load(Ordering::Relaxed));

        crate::sys::lock(&PENDING).clear();
    }

    #[test]
    fn take_pending_on_matches_only_target_socket() {
        let _one = crate::sys::lock(&SERIAL);
        crate::sys::lock(&PENDING).clear();

        let ev = 0x4444usize;
        note_pending(
            10,
            Pending {
                socket: 5,
                from: 0x1000,
                cap: 16,
                routine: None,
                event: ev,
            },
        );
        note_pending(
            11,
            Pending {
                socket: 6,
                from: 0x2000,
                cap: 16,
                routine: None,
                event: 0,
            },
        );

        assert!(take_pending_on(5, 0).is_none());
        // Mismatched socket leaves entry and event counts untouched.
        assert!(take_pending_on(6, 10).is_none());
        assert_eq!(EVENT_PENDING.load(Ordering::Relaxed), 1);
        assert_eq!(EVENT_MASK.load(Ordering::Acquire), event_bit(ev));

        // Matching socket removes entry and updates event mask in one lock.
        assert!(take_pending_on(5, 10).is_some_and(|p| p.socket == 5 && p.from == 0x1000));
        assert_eq!(EVENT_PENDING.load(Ordering::Relaxed), 0);
        assert_eq!(EVENT_MASK.load(Ordering::Acquire), 0);
        assert!(ANY_PENDING.load(Ordering::Relaxed));
        assert!(take_pending_on(5, 10).is_none());

        assert!(take_pending_on(6, 11).is_some_and(|p| p.socket == 6 && p.from == 0x2000));
        assert!(!ANY_PENDING.load(Ordering::Relaxed));

        crate::sys::lock(&PENDING).clear();
    }

    #[test]
    fn readable_page_cache_promotes_reused_pages_and_respects_ttl_and_boundaries() {
        let mut cache = ReadablePageCache::new();
        let t0 = std::time::Instant::now();
        let mut probes = 0usize;

        // First two accesses on the same 4 KiB page both probe; the second promotes.
        assert!(cache.is_readable(0x20_0010, 16, t0, |_, _| {
            probes += 1;
            true
        }));
        assert_eq!(probes, 1);
        assert!(cache.is_readable(0x20_0040, 16, t0, |_, _| {
            probes += 1;
            true
        }));
        assert_eq!(probes, 2);

        // Steady-state hits within TTL skip VirtualQuery.
        let within = t0 + std::time::Duration::from_millis(10);
        assert!(cache.is_readable(0x20_0080, 28, within, |_, _| {
            probes += 1;
            true
        }));
        assert_eq!(probes, 2);

        // After TTL expiry, re-probes and refreshes when still readable.
        let expired = t0 + PAGE_CACHE_TTL + std::time::Duration::from_millis(1);
        assert!(cache.is_readable(0x20_0080, 28, expired, |_, _| {
            probes += 1;
            true
        }));
        assert_eq!(probes, 3);

        // If a subsequent re-probe fails (page freed), evicts the slot and returns false.
        let expired2 = expired + PAGE_CACHE_TTL + std::time::Duration::from_millis(1);
        assert!(!cache.is_readable(0x20_0080, 28, expired2, |_, _| {
            probes += 1;
            false
        }));
        assert_eq!(probes, 4);
        assert!(cache.is_readable(0x20_0080, 28, expired2, |_, _| {
            probes += 1;
            true
        }));
        assert_eq!(probes, 5);

        // Page-crossing span always bypasses the single-page cache.
        assert!(cache.is_readable(0x20_0ff8, 16, within, |_, _| {
            probes += 1;
            true
        }));
        assert_eq!(probes, 6);

        // Null/low addresses, zero len, and overflow return false without probing.
        assert!(!cache.is_readable(0x1000, 16, within, |_, _| {
            probes += 1;
            true
        }));
        assert!(!cache.is_readable(0x20_0010, 0, within, |_, _| {
            probes += 1;
            true
        }));
        assert!(!cache.is_readable(usize::MAX - 4, 16, within, |_, _| {
            probes += 1;
            true
        }));
        assert_eq!(probes, 6);
    }
}
