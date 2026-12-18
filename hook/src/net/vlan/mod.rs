//! Per-instance virtual LAN isolation for multi-instance and split-screen play.
//!
//! When several copies of a game run on one PC, built-in LAN multiplayer breaks in four
//! ways: (1) every copy shares one IP address, so games that key peers by IP collide past
//! two players; (2) fixed LAN UDP/TCP ports collide (`WSAEADDRINUSE`) or steal packets
//! under `SO_REUSEADDR`; (3) hardcoded loopback bridges (`127.0.x.y`, `127.3.x.y`)
//! collide across copies; and (4) adapter queries return identical IP and MAC addresses.
//!
//! This layer gives each local player slot a synthetic RFC1918 virtual LAN identity in
//! `10.240.0.0/12` (mask `255.240.0.0`, broadcast `10.255.255.255`) derived from its
//! PeerParty `PeerId`, backed 1:1 in the Windows kernel by a real loopback address
//! `127.100.0.<slot+1>` (zero admin rights, zero drivers, kernel-to-kernel speed).
//! Explicit loopback binds (`127.0..15.x.y`) are namespaced per slot into `127.0..63.x.y`
//! (and `127.128..175.x.y` for slots 4..15), keeping `127.80..95.x.y` (PeerParty's HTTPS
//! server) and `127.100.0.x` (virtual LAN backing) completely separate.
//!
//! Unbound TCP/UDP sockets to external servers stay completely untouched, TCP
//! `bind(0.0.0.0:0)` is deferred until `connect`/`ConnectEx`/`listen` so external
//! `ConnectEx` never breaks, and bound UDP sockets reaching external hosts transparently
//! use a lazy companion external socket. Active only when `PEERPARTY_MULTI_INSTANCE` is
//! set and not skipped (`PEERPARTY_SKIP=vlan`), including in Official Servers mode.

mod board;
mod hooks;
mod routing;
#[cfg(test)]
mod tests;

pub use hooks::{attach_iphlpapi, attach_winsock};
pub use routing::{
    ConnectAction, UdpSendAction, fix_interface_list, local_dns_ip, plan_udp_send, rewrite_connect,
    rewrite_inbound_addr, rewrite_local_addr,
};

use peerparty_core::sync::{RwLock, traced};
use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::os::windows::io::AsRawSocket;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, OnceLock};
use std::time::{Duration, Instant};

use peerparty_core::fwd::{self, Forwarder};
use peerparty_core::{Identity, PeerId, redact};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    IF_TYPE_SOFTWARE_LOOPBACK, IP_ADAPTER_ADDRESSES_LH, IP_ADAPTER_INFO, MIB_IPADDRTABLE,
};
use windows_sys::Win32::Networking::WinSock::{
    AF_INET, AF_INET6, IN_ADDR, IP_ADD_MEMBERSHIP, IP_DROP_MEMBERSHIP, IP_MULTICAST_IF,
    IP_MULTICAST_LOOP, IPPROTO_IP, IPPROTO_IPV6, IPV6_V6ONLY, SO_BROADCAST, SO_RCVBUF, SO_TYPE,
    SOCK_DGRAM, SOCKADDR, SOCKADDR_IN, SOL_SOCKET, WSAIoctl, WSASetLastError, getsockname,
    getsockopt, setsockopt,
};
use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
use windows_sys::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleFileNameW, GetModuleHandleExW,
};
use windows_sys::Win32::System::Memory::UnmapViewOfFile;

use crate::log;
use crate::sys::pe::Export;

use board::{claim_slot, open_board, register_in_board, unregister_from_board, with_snapshot};
use hooks::HOOKS as VLAN_HOOKS;
use routing::get_or_alloc_ext_alias;

pub const MAX_SLOTS: usize = 16;
const MAX_SLOT_PIDS: usize = 4;
const MAX_PORTS: usize = 64;
const MAX_MCAST: usize = 16;
const BOARD_MAGIC: u32 = 0x5050_564C; // "PPVL"
const BOARD_VERSION: u32 = 1;
const VLAN_MASK: Ipv4Addr = Ipv4Addr::new(255, 240, 0, 0);
const VLAN_GATEWAY: Ipv4Addr = Ipv4Addr::new(10, 240, 0, 1);
const VLAN_BROADCAST: Ipv4Addr = Ipv4Addr::new(10, 255, 255, 255);
const SIO_GET_INTERFACE_LIST: u32 = 0x4004_747F;
const SIO_UDP_CONNRESET: u32 = 0x9800_000C;
const IFF_UP: u32 = 0x0000_0001;
const IFF_LOOPBACK: u32 = 0x0000_0004;
const IF_OPER_STATUS_UP: i32 = 1;
const IF_OPER_STATUS_DOWN: i32 = 2;
const MAX_DNS_CACHE: usize = 512;
const MAX_ALIASED_PEERS_PER_SOCK: usize = 64;
const MAX_EXT_ALIASES_PER_SOCK: usize = 512;
const HARD_MAX_EXT_ALIASES_PER_SOCK: usize = 1024;
const EXT_ALIAS_REUSE_IDLE: Duration = Duration::from_secs(1);
const EXT_UDP_RCVBUF_BYTES: i32 = 512 * 1024;
const SNAPSHOT_TTL: Duration = Duration::from_millis(50);

// --- Shared-memory virtual LAN board (identical layout on x86 and x64) ----------------

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct McastEntry {
    group: [u8; 4],
    port: u16,
    _pad: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SlotEntry {
    pids: [u32; MAX_SLOT_PIDS],
    peer_id: [u8; 16],
    virtual_ip: [u8; 4],
    backing_ip: [u8; 4],
    udp_ports: [u16; MAX_PORTS],
    tcp_ports: [u16; MAX_PORTS],
    loopback_udp_ports: [u16; MAX_PORTS],
    loopback_tcp_ports: [u16; MAX_PORTS],
    mcast: [McastEntry; MAX_MCAST],
}

#[repr(C)]
struct VlanBoardShm {
    magic: u32,
    version: u32,
    slots: [SlotEntry; MAX_SLOTS],
}

struct BoardMapping {
    _mapping: HANDLE,
    mutex: HANDLE,
    ptr: *mut VlanBoardShm,
}

// SAFETY: Access to `ptr` is always serialized through the named Windows mutex `mutex`.
unsafe impl Send for BoardMapping {}
unsafe impl Sync for BoardMapping {}

impl Drop for BoardMapping {
    fn drop(&mut self) {
        unsafe {
            if !self.ptr.is_null() {
                UnmapViewOfFile(
                    windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS {
                        Value: self.ptr.cast(),
                    },
                );
            }
            if !self.mutex.is_null() && self.mutex != INVALID_HANDLE_VALUE {
                CloseHandle(self.mutex);
            }
            if !self._mapping.is_null() && self._mapping != INVALID_HANDLE_VALUE {
                CloseHandle(self._mapping);
            }
        }
    }
}

#[derive(Clone)]
struct SlotSnap {
    slot: usize,
    peer_id: PeerId,
    virtual_ip: Ipv4Addr,
    backing_ip: Ipv4Addr,
    udp_ports: Vec<u16>,
    tcp_ports: Vec<u16>,
    loopback_udp_ports: Vec<u16>,
    loopback_tcp_ports: Vec<u16>,
    mcast: Vec<(Ipv4Addr, u16)>,
}

struct State {
    slot: u32,
    peer_id: PeerId,
    virtual_ip: Ipv4Addr,
    virtual_mac: [u8; 6],
    backing_ip: Ipv4Addr,
    loopback_base: u8,
    loopback_span: u8,
    hostname_lower: String,
    synthetic_hostname: Option<String>,
    real_ifaces: OnceLock<(Vec<Ipv4Addr>, Vec<Ipv4Addr>)>,
    board: Option<BoardMapping>,
    snap: traced::Mutex<(Option<Instant>, Vec<SlotSnap>)>,
}

// --- Per-socket tracking & companion external UDP state -------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SockKind {
    /// TCP socket whose `bind(0.0.0.0:0)` was deferred so external `ConnectEx` stays native.
    DeferredTcp { v6: bool },
    /// Socket bound to `backing_ip:port` on the virtual LAN.
    VlanBound {
        is_udp: bool,
        port: u16,
        v6: bool,
        mcast_loop: bool,
    },
    /// Socket bound to this slot's namespaced loopback `127.(base+a).b.c:port`.
    LoopbackBound {
        is_udp: bool,
        orig_ip: Ipv4Addr,
        port: u16,
    },
}

struct ExtAlias {
    sock: Arc<UdpSocket>,
    local: SocketAddrV4,
    _own: peerparty_core::own::Held,
    last_used: Instant,
    connected: bool,
}

pub struct ExtUdp {
    slot: u32,
    sock: UdpSocket,
    dead: Arc<AtomicBool>,
    aliases: Arc<traced::Mutex<HashMap<SocketAddrV4, ExtAlias>>>,
    by_local: Arc<traced::Mutex<HashMap<SocketAddrV4, SocketAddrV4>>>,
}

impl ExtUdp {
    pub fn send_to(&self, data: &[u8], dest: SocketAddrV4) -> std::io::Result<usize> {
        let _bypass = BypassGuard::enter();
        self.sock.send_to(data, dest)
    }

    /// Returns a bidirectional loopback alias for a connected `VlanBound` UDP socket so
    /// `connect(external_ip:port)` + `send()`/`recv()`/`getpeername()` work natively.
    fn connect_alias(&self, dest: SocketAddrV4) -> Option<SocketAddrV4> {
        let (asock, alocal, already_connected) =
            get_or_alloc_ext_alias(&self.aliases, &self.by_local, dest, self.slot, true)?;
        if !already_connected {
            let _bypass = BypassGuard::enter();
            let started = (|| -> Option<()> {
                let tx_ext = self.sock.try_clone().ok()?;
                let rx_local = asock.try_clone().ok()?;
                let _ = rx_local.set_read_timeout(Some(Duration::from_millis(100)));
                let dead = self.dead.clone();
                std::thread::Builder::new()
                    .name("peerparty-vlan-ext-tx".into())
                    .spawn(move || {
                        let _bypass = BypassGuard::enter();
                        let mut buf = vec![0u8; 65536];
                        while !dead.load(Ordering::Relaxed) {
                            let Ok(n) = rx_local.recv(&mut buf) else {
                                continue;
                            };
                            let _ = tx_ext.send_to(&buf[..n], dest);
                        }
                    })
                    .ok()?;
                Some(())
            })();
            if started.is_none() {
                if let Some(entry) = crate::sys::lock(&self.aliases).get_mut(&dest) {
                    entry.connected = false;
                }
                return None;
            }
        }
        Some(alocal)
    }
}

const MAX_UDP_ROUTE_LOGS: usize = 64;

/// Consolidated process-global state for virtual LAN isolation, per-socket tracking,
/// companion external UDP relays, and caller-classification caches.
///
/// Lock discipline:
/// - `sockets`, `aliased_peers`, and `own_sockets` are leaf `RwLock`s; `dns_ips`,
///   `module_net_cache`, and `udp_route_logged` are leaf mutexes. Never hold any of them
///   across WinSock calls, board snapshot operations, or other `VlanRuntime` locks.
/// - `ext_udp` must be dropped before dropping an `ExtUdp` (whose `Drop` closes its
///   `UdpSocket` via `closesocket`).
/// - `ext_by_local` is a leaf mutex; it may be acquired inside `ExtUdp::aliases` cleanup
///   or allocation, never in the reverse order.
/// - `lan_wanted`, `last_fwd_sync_ms`, `aliased_any`, `udp_route_logged_count`, and
///   `inbound_logged` are lock-free atomics;
///   `state`, `overlapped_sink`, `hook_range`, and `start_time` are write-once `OnceLock`s.
struct VlanRuntime {
    state: OnceLock<Option<State>>,
    /// Set once the game binds a virtual LAN port or sends a broadcast while PeerParty
    /// networking is on, waking `ipfwd`'s starter thread for non-SDK native-LAN games.
    lan_wanted: AtomicBool,
    last_fwd_sync_ms: AtomicU64,
    sockets: LazyLock<RwLock<HashMap<usize, SockKind>>>,
    /// Per-socket peer-address aliases kept separately from `sockets` so dialing a local slot
    /// via `127.0.0.1` or the PC's real LAN IP never overwrites a socket's `VlanBound` state.
    aliased_peers: LazyLock<RwLock<HashMap<usize, HashMap<SocketAddrV4, Ipv4Addr>>>>,
    /// Fast lock-free guard for `aliased_peers` so inbound packets skip the lock when empty.
    aliased_any: AtomicBool,
    /// Cached socket ownership (`true` = PeerParty's own socket, never rewritten by `vlan` on
    /// send or receive; `false` = game socket, avoiding repeated stack walks on unbound sends).
    own_sockets: LazyLock<RwLock<HashMap<usize, bool>>>,
    ext_udp: LazyLock<traced::Mutex<HashMap<usize, Arc<ExtUdp>>>>,
    ext_by_local: LazyLock<traced::Mutex<HashMap<SocketAddrV4, SocketAddrV4>>>,
    overlapped_sink: OnceLock<Option<SocketAddrV4>>,
    dns_ips: LazyLock<traced::Mutex<(HashSet<Ipv4Addr>, VecDeque<Ipv4Addr>)>>,
    hook_range: OnceLock<(usize, usize)>,
    module_net_cache: LazyLock<traced::Mutex<Vec<(usize, bool)>>>,
    start_time: OnceLock<Instant>,
    /// Bounded set of `(route_kind, target_slot, dst_port)` pairs already logged for local
    /// UDP routing diagnostics so split-screen traffic is visible without spamming logs.
    udp_route_logged: LazyLock<traced::Mutex<HashSet<(u8, usize, u16)>>>,
    udp_route_logged_count: AtomicUsize,
    /// Bitmask of peer slots (`0..MAX_SLOTS`) whose first inbound rewrite has been logged.
    inbound_logged: AtomicU32,
}

impl VlanRuntime {
    const fn new() -> Self {
        Self {
            state: OnceLock::new(),
            lan_wanted: AtomicBool::new(false),
            last_fwd_sync_ms: AtomicU64::new(0),
            sockets: LazyLock::new(RwLock::default),
            aliased_peers: LazyLock::new(RwLock::default),
            aliased_any: AtomicBool::new(false),
            own_sockets: LazyLock::new(RwLock::default),
            ext_udp: LazyLock::new(|| traced::Mutex::new("vlan.ext_udp", HashMap::new())),
            ext_by_local: LazyLock::new(|| traced::Mutex::new("vlan.ext_by_local", HashMap::new())),
            overlapped_sink: OnceLock::new(),
            dns_ips: LazyLock::new(|| traced::Mutex::new("vlan.dns_ips", Default::default())),
            hook_range: OnceLock::new(),
            module_net_cache: LazyLock::new(|| {
                traced::Mutex::new("vlan.module_net_cache", Vec::new())
            }),
            start_time: OnceLock::new(),
            udp_route_logged: LazyLock::new(|| {
                traced::Mutex::new("vlan.udp_route_logged", HashSet::new())
            }),
            udp_route_logged_count: AtomicUsize::new(0),
            inbound_logged: AtomicU32::new(0),
        }
    }
}

static RUNTIME: VlanRuntime = VlanRuntime::new();

fn should_log_udp_route(kind: u8, target_slot: usize, port: u16) -> bool {
    if RUNTIME.udp_route_logged_count.load(Ordering::Relaxed) >= MAX_UDP_ROUTE_LOGS {
        return false;
    }
    let mut g = crate::sys::lock_order::lock_ordered(
        &RUNTIME.udp_route_logged,
        crate::sys::lock_order::LockLevel::Net,
        "vlan.udp_route_logged",
    );
    if g.len() >= MAX_UDP_ROUTE_LOGS {
        RUNTIME
            .udp_route_logged_count
            .store(g.len(), Ordering::Relaxed);
        return false;
    }
    let inserted = g.insert((kind, target_slot, port));
    if inserted {
        RUNTIME
            .udp_route_logged_count
            .store(g.len(), Ordering::Relaxed);
    }
    inserted
}

fn note_aliased_peer(s: usize, target_backing: SocketAddrV4, shown_ip: Ipv4Addr) {
    let mut all = RUNTIME.aliased_peers.write();
    let entry = all.entry(s).or_default();
    if entry.len() < MAX_ALIASED_PEERS_PER_SOCK || entry.contains_key(&target_backing) {
        entry.insert(target_backing, shown_ip);
        RUNTIME.aliased_any.store(true, Ordering::Release);
    }
}

fn aliased_peer_ip(s: usize, src: SocketAddrV4) -> Option<Ipv4Addr> {
    if !RUNTIME.aliased_any.load(Ordering::Acquire) {
        return None;
    }
    RUNTIME
        .aliased_peers
        .read()
        .get(&s)
        .and_then(|m| m.get(&src).copied())
}

fn clear_aliased_peers(s: usize) {
    if !RUNTIME.aliased_any.load(Ordering::Acquire) {
        return;
    }
    let mut all = RUNTIME.aliased_peers.write();
    all.remove(&s);
    if all.is_empty() {
        RUNTIME.aliased_any.store(false, Ordering::Release);
    }
}

/// Process-wide bound loopback UDP discard socket used to complete overlapped `WSASendTo` /
/// `WSASendMsg` calls natively via Windows (IOCP / `hEvent` / completion routine) when a
/// virtual-LAN send was already handled via `ExtUdp` or had an empty local fan-out.
pub fn overlapped_sink_addr() -> Option<SocketAddrV4> {
    *RUNTIME.overlapped_sink.get_or_init(|| {
        let _bypass = BypassGuard::enter();
        let sock = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).ok()?;
        let SocketAddr::V4(addr) = sock.local_addr().ok()? else {
            return None;
        };
        let small: i32 = 4096;
        unsafe {
            setsockopt(
                sock.as_raw_socket() as usize,
                SOL_SOCKET,
                SO_RCVBUF,
                (&small as *const i32).cast(),
                4,
            );
        }
        peerparty_core::own::udp(addr.port()).forever();
        // Keep open for the life of the process so loopback sends never trigger ICMP
        // Port Unreachable (`WSAECONNRESET`).
        std::mem::forget(sock);
        Some(addr)
    })
}

thread_local! {
    /// Re-entrancy and PeerParty-internal socket bypass depth on this thread.
    static BYPASS: Cell<u32> = const { Cell::new(0) };
    /// Marks Winsock calls made on behalf of the game from an in-hook SDK stand-in
    /// (such as GFWL's `XSocket*` wrappers) so `caller_is_peerparty()` treats them as
    /// game traffic rather than PeerParty's own sockets.
    static GAME_CALLER: Cell<u32> = const { Cell::new(0) };
}

pub struct BypassGuard;

impl BypassGuard {
    pub fn enter() -> Self {
        BYPASS.with(|b| b.set(b.get().saturating_add(1)));
        BypassGuard
    }
}

impl Drop for BypassGuard {
    fn drop(&mut self) {
        BYPASS.with(|b| b.set(b.get().saturating_sub(1)));
    }
}

pub fn bypassed() -> bool {
    BYPASS.with(|b| b.get() > 0)
}

#[cfg(test)]
pub struct GameCallerGuard;

#[cfg(test)]
impl GameCallerGuard {
    pub fn enter() -> Self {
        GAME_CALLER.with(|g| g.set(g.get().saturating_add(1)));
        GameCallerGuard
    }
}

#[cfg(test)]
impl Drop for GameCallerGuard {
    fn drop(&mut self) {
        GAME_CALLER.with(|g| g.set(g.get().saturating_sub(1)));
    }
}

pub fn enter_game_caller() {
    GAME_CALLER.with(|g| g.set(g.get().saturating_add(1)));
}

pub fn leave_game_caller() {
    GAME_CALLER.with(|g| g.set(g.get().saturating_sub(1)));
}

pub fn game_caller() -> bool {
    GAME_CALLER.with(|g| g.get() > 0)
}

pub fn note_own_socket(s: usize) {
    RUNTIME.own_sockets.write().insert(s, true);
}

pub fn note_socket_owner(s: usize, own: bool) {
    RUNTIME.own_sockets.write().insert(s, own);
}

pub fn own_socket_cached(s: usize) -> Option<bool> {
    RUNTIME.own_sockets.read().get(&s).copied()
}

pub fn is_own_socket(s: usize) -> bool {
    RUNTIME.own_sockets.read().get(&s).copied() == Some(true)
}

pub fn is_tracked_socket(s: usize) -> bool {
    RUNTIME.sockets.read().contains_key(&s)
}

#[cfg(test)]
pub(crate) fn clear_own_socket(s: usize) {
    RUNTIME.own_sockets.write().remove(&s);
}

/// Whether `vlan` should run in this process: multi-instance / split-screen runs, unless
/// skipped (`PEERPARTY_SKIP=vlan`). Runs in Official Servers mode too (`LOCAL_LAYERS`).
pub fn enabled() -> bool {
    let c = crate::config::HookConfig::global();
    c.process.active && c.split.multi_instance && !crate::net::skip("vlan")
}

pub fn active() -> bool {
    RUNTIME.state.get().is_some_and(Option::is_some)
}

/// This slot's virtual LAN IPv4 (`10.240.0.0/12`), when virtual LAN isolation is active.
pub fn own_virtual_ip() -> Option<Ipv4Addr> {
    state().map(|st| st.virtual_ip)
}

/// This slot's `(slot, peer_id, virtual_ip)`, when virtual LAN isolation is active.
pub fn own_slot_info() -> Option<(u32, PeerId, Ipv4Addr)> {
    state().map(|st| (st.slot, st.peer_id, st.virtual_ip))
}

/// Other live local player slots on the shared-memory virtual LAN board (`(slot, peer_id,
/// virtual_ip)`), sorted by slot. Works even when PeerParty's mesh isn't started (e.g.
/// Official Servers split-screen mode).
pub fn local_peers_snapshot() -> Vec<(u32, PeerId, Ipv4Addr)> {
    let Some(st) = state() else { return Vec::new() };
    let mut out: Vec<(u32, PeerId, Ipv4Addr)> = with_snapshot(st, false, |snap| {
        snap.iter()
            .filter(|e| e.slot != st.slot as usize)
            .map(|e| (e.slot as u32, e.peer_id, e.virtual_ip))
            .collect()
    });
    out.sort_by_key(|(slot, _, _)| *slot);
    out
}

fn peer_for_vlan_ip_in(st: &State, ip: Ipv4Addr) -> Option<PeerId> {
    if !fwd::is_vlan_ip(ip) {
        return None;
    }
    if ip == st.virtual_ip {
        return Some(st.peer_id);
    }
    with_snapshot(st, false, |snap| {
        snap.iter().find(|e| e.virtual_ip == ip).map(|e| e.peer_id)
    })
    .or_else(|| {
        with_snapshot(st, true, |snap| {
            snap.iter().find(|e| e.virtual_ip == ip).map(|e| e.peer_id)
        })
    })
}

/// Resolves a local virtual LAN IP (`10.240.0.0/12`) to its slot's `PeerId`.
pub fn peer_for_vlan_ip(ip: Ipv4Addr) -> Option<PeerId> {
    peer_for_vlan_ip_in(state()?, ip)
}

fn vlan_ip_for_peer_in(st: &State, peer: PeerId) -> Option<Ipv4Addr> {
    if peer == st.peer_id {
        return Some(st.virtual_ip);
    }
    with_snapshot(st, false, |snap| {
        snap.iter()
            .find(|e| e.peer_id == peer)
            .map(|e| e.virtual_ip)
    })
    .or_else(|| {
        with_snapshot(st, true, |snap| {
            snap.iter()
                .find(|e| e.peer_id == peer)
                .map(|e| e.virtual_ip)
        })
    })
}

/// Resolves a local slot's `PeerId` to its virtual LAN IP (`10.240.0.0/12`).
pub fn vlan_ip_for_peer(peer: PeerId) -> Option<Ipv4Addr> {
    vlan_ip_for_peer_in(state()?, peer)
}

/// Resolves another local split-screen slot's kernel backing IP (`127.100.0.<slot+1>`)
/// to its `PeerId` (returns `None` for our own slot or non-backing addresses).
pub fn other_slot_peer_for_backing(ip: std::net::IpAddr) -> Option<PeerId> {
    let v4 = match ip {
        std::net::IpAddr::V4(v4) => v4,
        std::net::IpAddr::V6(v6) => v6.to_ipv4_mapped()?,
    };
    let slot = slot_of_backing(v4)?;
    let st = state()?;
    if slot == st.slot as usize {
        return None;
    }
    with_snapshot(st, false, |snap| {
        snap.iter().find(|e| e.slot == slot).map(|e| e.peer_id)
    })
    .or_else(|| {
        with_snapshot(st, true, |snap| {
            snap.iter().find(|e| e.slot == slot).map(|e| e.peer_id)
        })
    })
}

pub fn lan_wanted() -> bool {
    RUNTIME.lan_wanted.load(Ordering::Relaxed)
}

fn mark_lan_wanted() {
    if !crate::net::official_servers() && !crate::net::skip("ipfwd") {
        RUNTIME.lan_wanted.store(true, Ordering::Relaxed);
    }
}

/// Records real IPv4 addresses returned by DNS lookups so the Public Sessions SSRF guard
/// distinguishes hostname-resolved servers from raw IPs embedded in stranger packets.
pub fn note_dns_ips(ips: &[Ipv4Addr]) {
    if ips.is_empty() || !active() {
        return;
    }
    let mut cache = crate::sys::lock_order::lock_ordered(
        &RUNTIME.dns_ips,
        crate::sys::lock_order::LockLevel::Net,
        "vlan.dns_ips",
    );
    for &ip in ips {
        if cache.0.insert(ip) {
            cache.1.push_back(ip);
            while cache.1.len() > MAX_DNS_CACHE {
                if let Some(old) = cache.1.pop_front() {
                    cache.0.remove(&old);
                }
            }
        }
    }
}

fn dns_resolved(ip: Ipv4Addr) -> bool {
    crate::sys::lock_order::lock_ordered(
        &RUNTIME.dns_ips,
        crate::sys::lock_order::LockLevel::Net,
        "vlan.dns_ips",
    )
    .0
    .contains(&ip)
}

/// Maps a local slot `0..16` to its `(second_octet_base, span)` loopback namespace inside
/// `127.0.0.0/8`: slots 0..3 get 16 `/16` blocks each (`0..15`, `16..31`, `32..47`,
/// `48..63`), and slots 4..15 get 4 `/16` blocks each (`128..175`), never touching
/// `127.80..95` (PeerParty HTTPS) or `127.100` (virtual LAN backing).
pub(crate) fn slot_loopback_range(slot: u32) -> (u8, u8) {
    if slot < 4 {
        ((slot as u8) * 16, 16)
    } else {
        (128 + ((slot - 4).min(11) as u8) * 4, 4)
    }
}

/// Translates a game loopback IP (`127.a.b.c`, `a < span`) into slot `slot`'s kernel
/// loopback namespace (`127.(base + a).b.c`). Slot 0 is the identity mapping.
pub(crate) fn to_slot_loopback(ip: Ipv4Addr, base: u8, span: u8) -> Option<Ipv4Addr> {
    let o = ip.octets();
    if o[0] != 127 || o[1] >= span {
        return None;
    }
    Some(Ipv4Addr::new(127, base.wrapping_add(o[1]), o[2], o[3]))
}

/// Reverse-translates a kernel loopback address in slot `slot`'s namespace back to the
/// `127.0..span.b.c` address the game expects.
pub(crate) fn from_slot_loopback(ip: Ipv4Addr, base: u8, span: u8) -> Option<Ipv4Addr> {
    if base == 0 {
        return None;
    }
    let o = ip.octets();
    if o[0] != 127 || o[1] < base || o[1] >= base.saturating_add(span) {
        return None;
    }
    Some(Ipv4Addr::new(127, o[1] - base, o[2], o[3]))
}

/// Backing loopback IP in the Windows kernel for slot `slot` (`127.100.0.<slot+1>`).
pub(crate) fn backing_for_slot(slot: u32) -> Ipv4Addr {
    Ipv4Addr::new(127, 100, 0, (slot.min((MAX_SLOTS - 1) as u32) + 1) as u8)
}

/// Slot index `0..16` for a kernel backing address `127.100.0.1..16`.
pub(crate) fn slot_of_backing(ip: Ipv4Addr) -> Option<usize> {
    let o = ip.octets();
    if o[0] == 127 && o[1] == 100 && o[2] == 0 && (1..=MAX_SLOTS as u8).contains(&o[3]) {
        Some((o[3] - 1) as usize)
    } else {
        None
    }
}

/// Returns `(base, end)` of `peerparty_hook.dll` in memory (cached once).
fn hook_image_range() -> (usize, usize) {
    *RUNTIME.hook_range.get_or_init(|| {
        let mut m = std::ptr::null_mut();
        let flags =
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
        if unsafe { GetModuleHandleExW(flags, hook_image_range as *const () as *const u16, &mut m) }
            == 0
            || m.is_null()
        {
            return (0, 0);
        }
        let base = m as usize;
        // Read SizeOfImage from the PE optional header (offset 0x50 from PE signature).
        let size = unsafe {
            let e_lfanew = std::ptr::read_unaligned((base + 0x3c) as *const u32) as usize;
            std::ptr::read_unaligned((base + e_lfanew + 0x50) as *const u32) as usize
        };
        (base, base.saturating_add(size))
    })
}

fn is_system_net_module(addr: usize) -> bool {
    let mut m = std::ptr::null_mut();
    let flags =
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
    if unsafe { GetModuleHandleExW(flags, addr as *const u16, &mut m) } == 0 || m.is_null() {
        return false;
    }
    let base = m as usize;
    if let Some((_, is_net)) = crate::sys::lock_order::lock_ordered(
        &RUNTIME.module_net_cache,
        crate::sys::lock_order::LockLevel::Net,
        "vlan.module_net_cache",
    )
    .iter()
    .find(|(b, _)| *b == base)
    {
        return *is_net;
    }
    let mut buf = [0u16; 260];
    let len = unsafe { GetModuleFileNameW(m, buf.as_mut_ptr(), buf.len() as u32) } as usize;
    let name = String::from_utf16_lossy(&buf[..len]).to_ascii_lowercase();
    let file = name.rsplit('\\').next().unwrap_or(&name);
    let is_net = matches!(
        file,
        "ws2_32.dll"
            | "mswsock.dll"
            | "iphlpapi.dll"
            | "dnsapi.dll"
            | "nsi.dll"
            | "winnsi.dll"
            | "fwpuclnt.dll"
    );
    let mut cache = crate::sys::lock_order::lock_ordered(
        &RUNTIME.module_net_cache,
        crate::sys::lock_order::LockLevel::Net,
        "vlan.module_net_cache",
    );
    if cache.len() < 128 {
        cache.push((base, is_net));
    }
    is_net
}

/// Whether the immediate non-Winsock caller of a hooked control-plane API is inside
/// `peerparty_hook.dll` (PeerParty's own mesh, forwarder, HTTPS, STUN, DHT or IPC),
/// rather than the game (even when the game is running inside an SDK callback we invoked).
#[inline(never)]
pub fn caller_is_peerparty() -> bool {
    if bypassed() {
        return true;
    }
    if game_caller() {
        return false;
    }
    let (base, end) = hook_image_range();
    if base == 0 {
        return false;
    }
    let mut frames = [std::ptr::null_mut(); 10];
    // Skip `caller_is_peerparty` itself (`frames[0]` is our `#[inline(never)]` detour,
    // `frames[1]` is the detour's caller).
    let n = unsafe {
        RtlCaptureStackBackTrace(
            1,
            frames.len() as u32,
            frames.as_mut_ptr(),
            std::ptr::null_mut(),
        )
    } as usize;
    let start = 1.min(n);
    for &f in &frames[start..n] {
        let a = f as usize;
        if a == 0 {
            return false;
        }
        if a >= base && a < end {
            return true;
        }
        if is_system_net_module(a) {
            continue;
        }
        return false;
    }
    false
}

fn peer_id_for_slot(dir: &std::path::Path, slot: u32, dedicated: bool) -> PeerId {
    if dedicated {
        let server_idx = ((MAX_SLOTS - 1) as u32).saturating_sub(slot);
        Identity::server_peer_id(dir, server_idx)
    } else {
        Identity::slot_peer_id(dir, slot)
    }
}

/// Initializes virtual LAN state (once) if enabled. Safe to call multiple times.
pub fn init() -> bool {
    if !enabled() {
        return false;
    }
    RUNTIME
        .state
        .get_or_init(|| {
            let _bypass = BypassGuard::enter();
            let game_key = crate::net::game_key();
            let board = open_board(&game_key);
            let dedicated = crate::net::dedicated_by_process();
            let preferred = (!dedicated)
                .then(|| {
                    crate::config::HookConfig::global()
                        .split
                        .player_slot
                        .filter(|&s| (s as usize) < MAX_SLOTS)
                })
                .flatten();
            let slot = claim_slot(board.as_ref(), preferred, dedicated);
            let dir = Identity::default_dir();
            let peer_id = peer_id_for_slot(&dir, slot, dedicated);
            let virtual_ip = redact::vlan_ip(&peer_id.0);
            let virtual_mac = redact::vlan_mac(&peer_id.0);
            let backing_ip = backing_for_slot(slot);
            let (loopback_base, loopback_span) = slot_loopback_range(slot);
            let hostname_lower = real_hostname().to_ascii_lowercase();
            let synthetic_hostname = public_synthetic_hostname(&peer_id);
            if let Some(b) = &board {
                register_in_board(b, slot as usize, peer_id, virtual_ip, backing_ip);
            }
            let st = State {
                slot,
                peer_id,
                virtual_ip,
                virtual_mac,
                backing_ip,
                loopback_base,
                loopback_span,
                hostname_lower,
                synthetic_hostname,
                real_ifaces: OnceLock::new(),
                board,
                snap: traced::Mutex::new("vlan.snap", (None, Vec::new())),
            };
            log!(
                "vlan: slot {slot} virtual={virtual_ip}/12 mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} backing={backing_ip} loopback_base=127.{loopback_base}.0.0 (span {loopback_span})",
                virtual_mac[0],
                virtual_mac[1],
                virtual_mac[2],
                virtual_mac[3],
                virtual_mac[4],
                virtual_mac[5]
            );
            Some(st)
        })
        .is_some()
}

pub fn on_exit() {
    let Some(Some(st)) = RUNTIME.state.get() else {
        return;
    };
    if let Some(b) = &st.board {
        unregister_from_board(b, st.slot as usize);
    }
    let exts: Vec<Arc<ExtUdp>> = crate::sys::lock(&RUNTIME.ext_udp)
        .drain()
        .map(|(_, e)| e)
        .collect();
    for e in exts {
        e.dead.store(true, Ordering::Relaxed);
    }
}

/// Syncs `Forwarder` with virtual LAN mode and the current set of same-PC slot `PeerId`s
/// so `Forwarder` presents remote peers in `10.240.0.0/12` and skips duplicate broadcasts
/// to local slots.
pub fn sync_forwarder(f: &Arc<Forwarder>) {
    let Some(Some(st)) = RUNTIME.state.get() else {
        return;
    };
    if !f.vlan_mode() {
        f.set_vlan_mode(true);
    }
    let now_ms = RUNTIME
        .start_time
        .get_or_init(Instant::now)
        .elapsed()
        .as_millis() as u64;
    let prev = RUNTIME.last_fwd_sync_ms.load(Ordering::Relaxed);
    if now_ms.saturating_sub(prev) < 500 && prev != 0 {
        return;
    }
    RUNTIME.last_fwd_sync_ms.store(now_ms, Ordering::Relaxed);
    let locals: Vec<PeerId> =
        with_snapshot(st, false, |snap| snap.iter().map(|s| s.peer_id).collect());
    f.set_local_peers(&locals);
}

fn state() -> Option<&'static State> {
    RUNTIME.state.get()?.as_ref()
}

/// Synthetic RFC-safe hostname used in Public Sessions mode so games that put
/// `gethostname()` into LAN server names don't leak the PC's computer name.
fn public_synthetic_hostname(peer: &PeerId) -> Option<String> {
    if crate::config::HookConfig::global().net.public != Some(true) {
        return None;
    }
    let raw = std::env::var(peerparty_protocol::env::PUBLIC_NAME)
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("player-{}", &peer.hex()[..6]));
    let clean: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .take(24)
        .collect();
    Some(if clean.is_empty() {
        format!("player-{}", &peer.hex()[..6])
    } else {
        clean
    })
}

fn real_hostname() -> String {
    let mut buf = [0u16; 256];
    let mut len = buf.len() as u32;
    let ok = unsafe {
        windows_sys::Win32::System::SystemInformation::GetComputerNameExW(
            windows_sys::Win32::System::SystemInformation::ComputerNameDnsHostname,
            buf.as_mut_ptr(),
            &mut len,
        )
    };
    if ok != 0 && len > 0 {
        String::from_utf16_lossy(&buf[..len as usize])
    } else {
        String::new()
    }
}

/// Lazily snapshots the PC's real non-loopback IPv4 addresses and directed subnet
/// broadcasts outside the Windows loader lock, calling the unhooked `GetAdaptersAddresses`.
fn real_interfaces(st: &State) -> (&[Ipv4Addr], &[Ipv4Addr]) {
    if let Some((ips, subs)) = st.real_ifaces.get() {
        return (ips, subs);
    }
    if crate::watch::in_loader() {
        return (&[], &[]);
    }
    let (ips, subs) = st.real_ifaces.get_or_init(|| {
        let _bypass = BypassGuard::enter();
        snapshot_real_interfaces()
    });
    (ips, subs)
}

fn snapshot_real_interfaces() -> (Vec<Ipv4Addr>, Vec<Ipv4Addr>) {
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
        GetAdaptersAddresses,
    };
    let mut ips = Vec::new();
    let mut subnets = Vec::new();
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut len = 16384u32;
    // Use a `u64`-backed buffer so `IP_ADAPTER_ADDRESSES_LH` is always 8-byte aligned.
    let mut buf = vec![0u64; (len as usize).div_ceil(size_of::<u64>())];
    let call_gaa = |buf: &mut [u64], len: &mut u32| -> u32 {
        match VLAN_HOOKS.get_adapters_addresses.get() {
            Some(real) => unsafe {
                real.call(
                    AF_INET as u32,
                    flags,
                    std::ptr::null_mut(),
                    buf.as_mut_ptr().cast(),
                    len,
                )
            },
            None => unsafe {
                GetAdaptersAddresses(
                    AF_INET as u32,
                    flags,
                    std::ptr::null_mut(),
                    buf.as_mut_ptr().cast(),
                    len,
                )
            },
        }
    };
    let mut rc = call_gaa(&mut buf, &mut len);
    if rc == 111 && len > 0 && len <= 1_048_576 {
        buf.resize((len as usize).div_ceil(size_of::<u64>()), 0);
        rc = call_gaa(&mut buf, &mut len);
    }
    if rc == 0 {
        let mut p = buf.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        while !p.is_null() {
            let a = unsafe { &*p };
            if a.IfType != IF_TYPE_SOFTWARE_LOOPBACK {
                let mut u = a.FirstUnicastAddress;
                while !u.is_null() {
                    let ua = unsafe { &*u };
                    if !ua.Address.lpSockaddr.is_null()
                        && ua.Address.iSockaddrLength >= size_of::<SOCKADDR_IN>() as i32
                    {
                        let sin =
                            unsafe { ua.Address.lpSockaddr.cast::<SOCKADDR_IN>().read_unaligned() };
                        if sin.sin_family == AF_INET {
                            let ip =
                                Ipv4Addr::from(unsafe { sin.sin_addr.S_un.S_addr }.to_ne_bytes());
                            if !ip.is_loopback() && !ip.is_unspecified() && !ips.contains(&ip) {
                                ips.push(ip);
                            }
                            if ua.OnLinkPrefixLength > 0 && ua.OnLinkPrefixLength < 32 {
                                let mask = !0u32 << (32 - ua.OnLinkPrefixLength);
                                let bcast = Ipv4Addr::from(u32::from(ip) | !mask);
                                if !subnets.contains(&bcast) {
                                    subnets.push(bcast);
                                }
                            }
                        }
                    }
                    u = ua.Next;
                }
            }
            p = a.Next;
        }
    }
    (ips, subnets)
}
