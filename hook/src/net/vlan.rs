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

use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::os::windows::io::AsRawSocket;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

use peerparty_core::fwd::{self, Forwarder};
use peerparty_core::{Identity, PeerId, redact};
use retour::GenericDetour;
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, INVALID_HANDLE_VALUE, SetLastError, STILL_ACTIVE, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    IF_TYPE_SOFTWARE_LOOPBACK, IP_ADAPTER_ADDRESSES_LH, IP_ADAPTER_INFO, MIB_IPADDRTABLE,
};
use windows_sys::Win32::Networking::WinSock::{
    AF_INET, AF_INET6, IN_ADDR, IP_ADD_MEMBERSHIP, IP_DROP_MEMBERSHIP, IP_MULTICAST_IF, IP_MULTICAST_LOOP,
    IPPROTO_IP, SOCKADDR, SOCKADDR_IN, SO_BROADCAST, SO_RCVBUF, SO_TYPE, SOCK_DGRAM, SOL_SOCKET,
    WSAGetLastError, WSAIoctl, WSASetLastError, getsockname, getsockopt, setsockopt,
};
use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
use windows_sys::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleFileNameW, GetModuleHandleExW,
};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_ALL_ACCESS, MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile,
};
use windows_sys::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcessId, GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    ReleaseMutex, WaitForSingleObject,
};

use crate::log;
use crate::sys::pe::Export;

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
                UnmapViewOfFile(windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS { Value: self.ptr.cast() });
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
    snap: Mutex<(Instant, Vec<SlotSnap>)>,
}

static STATE: OnceLock<Option<State>> = OnceLock::new();
/// Set once the game binds a virtual LAN port or sends a broadcast while PeerParty
/// networking is on, waking `ipfwd`'s starter thread for non-SDK native-LAN games.
static LAN_WANTED: AtomicBool = AtomicBool::new(false);
static LAST_FWD_SYNC_MS: AtomicU64 = AtomicU64::new(0);

// --- Per-socket tracking & companion external UDP state -------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SockKind {
    /// TCP socket whose `bind(0.0.0.0:0)` was deferred so external `ConnectEx` stays native.
    DeferredTcp { v6: bool },
    /// Socket bound to `backing_ip:port` on the virtual LAN.
    VlanBound { is_udp: bool, port: u16, v6: bool, mcast_loop: bool },
    /// Socket bound to this slot's namespaced loopback `127.(base+a).b.c:port`.
    LoopbackBound { is_udp: bool, orig_ip: Ipv4Addr, port: u16 },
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
    aliases: Arc<Mutex<HashMap<SocketAddrV4, ExtAlias>>>,
    by_local: Arc<Mutex<HashMap<SocketAddrV4, SocketAddrV4>>>,
}

impl ExtUdp {
    pub fn send_to(&self, data: &[u8], dest: SocketAddrV4) -> std::io::Result<usize> {
        let _bypass = BypassGuard::enter();
        self.sock.send_to(data, dest)
    }

    /// Returns a bidirectional loopback alias for a connected `VlanBound` UDP socket so
    /// `connect(external_ip:port)` + `send()`/`recv()`/`getpeername()` work natively.
    fn connect_alias(&self, dest: SocketAddrV4) -> Option<SocketAddrV4> {
        let (asock, alocal, already_connected) = get_or_alloc_ext_alias(&self.aliases, &self.by_local, dest, self.slot, true)?;
        if !already_connected {
            let _bypass = BypassGuard::enter();
            let tx_ext = self.sock.try_clone().ok()?;
            let rx_local = asock.try_clone().ok()?;
            let _ = rx_local.set_read_timeout(Some(Duration::from_millis(100)));
            let dead = self.dead.clone();
            let _ = std::thread::Builder::new().name("peerparty-vlan-ext-tx".into()).spawn(move || {
                let _bypass = BypassGuard::enter();
                let mut buf = vec![0u8; 65536];
                while !dead.load(Ordering::Relaxed) {
                    let Ok(n) = rx_local.recv(&mut buf) else { continue };
                    let _ = tx_ext.send_to(&buf[..n], dest);
                }
            });
        }
        Some(alocal)
    }
}

static SOCKETS: LazyLock<Mutex<HashMap<usize, SockKind>>> = LazyLock::new(Mutex::default);
/// Per-socket peer-address aliases kept separately from `SOCKETS` so dialing a local slot
/// via `127.0.0.1` or the PC's real LAN IP never overwrites a socket's `VlanBound` state.
static ALIASED_PEERS: LazyLock<Mutex<HashMap<usize, HashMap<SocketAddrV4, Ipv4Addr>>>> = LazyLock::new(Mutex::default);
/// Cached socket ownership (`true` = PeerParty's own socket, never rewritten by `vlan` on
/// send or receive; `false` = game socket, avoiding repeated stack walks on unbound sends).
static OWN_SOCKETS: LazyLock<Mutex<HashMap<usize, bool>>> = LazyLock::new(Mutex::default);
static EXT_UDP: LazyLock<Mutex<HashMap<usize, Arc<ExtUdp>>>> = LazyLock::new(Mutex::default);
static EXT_BY_LOCAL: LazyLock<Mutex<HashMap<SocketAddrV4, SocketAddrV4>>> = LazyLock::new(Mutex::default);
static OVERLAPPED_SINK: OnceLock<Option<SocketAddrV4>> = OnceLock::new();
static DNS_IPS: LazyLock<Mutex<(HashSet<Ipv4Addr>, VecDeque<Ipv4Addr>)>> = LazyLock::new(Mutex::default);
static HOOK_RANGE: OnceLock<(usize, usize)> = OnceLock::new();
static MODULE_NET_CACHE: LazyLock<Mutex<Vec<(usize, bool)>>> = LazyLock::new(Mutex::default);
static START_TIME: OnceLock<Instant> = OnceLock::new();
/// Bounded set of `(route_kind, target_slot, dst_port)` pairs already logged for local
/// UDP routing diagnostics so split-screen traffic is visible without spamming logs.
static UDP_ROUTE_LOGGED: LazyLock<Mutex<HashSet<(u8, usize, u16)>>> = LazyLock::new(Mutex::default);
const MAX_UDP_ROUTE_LOGS: usize = 64;
/// Bitmask of peer slots (`0..MAX_SLOTS`) whose first inbound rewrite has been logged.
static INBOUND_LOGGED: AtomicU32 = AtomicU32::new(0);

fn should_log_udp_route(kind: u8, target_slot: usize, port: u16) -> bool {
    let mut g = crate::sys::lock(&UDP_ROUTE_LOGGED);
    g.len() < MAX_UDP_ROUTE_LOGS && g.insert((kind, target_slot, port))
}

fn note_aliased_peer(s: usize, target_backing: SocketAddrV4, shown_ip: Ipv4Addr) {
    let mut all = crate::sys::lock(&ALIASED_PEERS);
    let entry = all.entry(s).or_default();
    if entry.len() < MAX_ALIASED_PEERS_PER_SOCK || entry.contains_key(&target_backing) {
        entry.insert(target_backing, shown_ip);
    }
}

fn aliased_peer_ip(s: usize, src: SocketAddrV4) -> Option<Ipv4Addr> {
    crate::sys::lock(&ALIASED_PEERS).get(&s).and_then(|m| m.get(&src).copied())
}

/// Process-wide bound loopback UDP discard socket used to complete overlapped `WSASendTo` /
/// `WSASendMsg` calls natively via Windows (IOCP / `hEvent` / completion routine) when a
/// virtual-LAN send was already handled via `ExtUdp` or had an empty local fan-out.
pub fn overlapped_sink_addr() -> Option<SocketAddrV4> {
    *OVERLAPPED_SINK.get_or_init(|| {
        let _bypass = BypassGuard::enter();
        let sock = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).ok()?;
        let SocketAddr::V4(addr) = sock.local_addr().ok()? else { return None };
        let small: i32 = 4096;
        unsafe {
            setsockopt(sock.as_raw_socket() as usize, SOL_SOCKET, SO_RCVBUF, (&small as *const i32).cast(), 4);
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

pub struct GameCallerGuard;

impl GameCallerGuard {
    pub fn enter() -> Self {
        GAME_CALLER.with(|g| g.set(g.get().saturating_add(1)));
        GameCallerGuard
    }
}

impl Drop for GameCallerGuard {
    fn drop(&mut self) {
        GAME_CALLER.with(|g| g.set(g.get().saturating_sub(1)));
    }
}

pub fn game_caller() -> bool {
    GAME_CALLER.with(|g| g.get() > 0)
}

pub fn note_own_socket(s: usize) {
    crate::sys::lock(&OWN_SOCKETS).insert(s, true);
}

pub fn note_socket_owner(s: usize, own: bool) {
    crate::sys::lock(&OWN_SOCKETS).insert(s, own);
}

pub fn own_socket_cached(s: usize) -> Option<bool> {
    crate::sys::lock(&OWN_SOCKETS).get(&s).copied()
}

pub fn is_own_socket(s: usize) -> bool {
    matches!(crate::sys::lock(&OWN_SOCKETS).get(&s), Some(&true))
}

pub fn is_tracked_socket(s: usize) -> bool {
    crate::sys::lock(&SOCKETS).contains_key(&s)
}

#[cfg(test)]
pub(crate) fn clear_own_socket(s: usize) {
    crate::sys::lock(&OWN_SOCKETS).remove(&s);
}

/// Whether `vlan` should run in this process: multi-instance / split-screen runs, unless
/// skipped (`PEERPARTY_SKIP=vlan`). Runs in Official Servers mode too (`LOCAL_LAYERS`).
pub fn enabled() -> bool {
    let c = crate::config::HookConfig::global();
    c.active && c.multi_instance && !crate::net::skip("vlan")
}

pub fn active() -> bool {
    STATE.get().is_some_and(Option::is_some)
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
    let mut out: Vec<(u32, PeerId, Ipv4Addr)> = snapshot_board(st, false)
        .into_iter()
        .filter(|e| e.slot != st.slot as usize)
        .map(|e| (e.slot as u32, e.peer_id, e.virtual_ip))
        .collect();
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
    snapshot_board(st, false)
        .into_iter()
        .find(|e| e.virtual_ip == ip)
        .or_else(|| snapshot_board(st, true).into_iter().find(|e| e.virtual_ip == ip))
        .map(|e| e.peer_id)
}

/// Resolves a local virtual LAN IP (`10.240.0.0/12`) to its slot's `PeerId`.
pub fn peer_for_vlan_ip(ip: Ipv4Addr) -> Option<PeerId> {
    peer_for_vlan_ip_in(state()?, ip)
}

fn vlan_ip_for_peer_in(st: &State, peer: PeerId) -> Option<Ipv4Addr> {
    if peer == st.peer_id {
        return Some(st.virtual_ip);
    }
    snapshot_board(st, false)
        .into_iter()
        .find(|e| e.peer_id == peer)
        .or_else(|| snapshot_board(st, true).into_iter().find(|e| e.peer_id == peer))
        .map(|e| e.virtual_ip)
}

/// Resolves a local slot's `PeerId` to its virtual LAN IP (`10.240.0.0/12`).
pub fn vlan_ip_for_peer(peer: PeerId) -> Option<Ipv4Addr> {
    vlan_ip_for_peer_in(state()?, peer)
}

pub fn lan_wanted() -> bool {
    LAN_WANTED.load(Ordering::Relaxed)
}

fn mark_lan_wanted() {
    if !crate::net::official_servers() && !crate::net::skip("ipfwd") {
        LAN_WANTED.store(true, Ordering::Relaxed);
    }
}

/// Records real IPv4 addresses returned by DNS lookups so the Public Sessions SSRF guard
/// distinguishes hostname-resolved servers from raw IPs embedded in stranger packets.
pub fn note_dns_ips(ips: &[Ipv4Addr]) {
    if ips.is_empty() || !active() {
        return;
    }
    let mut cache = crate::sys::lock(&DNS_IPS);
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
    crate::sys::lock(&DNS_IPS).0.contains(&ip)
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
    *HOOK_RANGE.get_or_init(|| {
        let mut m = std::ptr::null_mut();
        let flags = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
        if unsafe { GetModuleHandleExW(flags, hook_image_range as *const () as *const u16, &mut m) } == 0 || m.is_null() {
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
    let flags = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
    if unsafe { GetModuleHandleExW(flags, addr as *const u16, &mut m) } == 0 || m.is_null() {
        return false;
    }
    let base = m as usize;
    if let Some((_, is_net)) = crate::sys::lock(&MODULE_NET_CACHE).iter().find(|(b, _)| *b == base) {
        return *is_net;
    }
    let mut buf = [0u16; 260];
    let len = unsafe { GetModuleFileNameW(m, buf.as_mut_ptr(), buf.len() as u32) } as usize;
    let name = String::from_utf16_lossy(&buf[..len]).to_ascii_lowercase();
    let file = name.rsplit('\\').next().unwrap_or(&name);
    let is_net = matches!(
        file,
        "ws2_32.dll" | "mswsock.dll" | "iphlpapi.dll" | "dnsapi.dll" | "nsi.dll" | "winnsi.dll" | "fwpuclnt.dll"
    );
    let mut cache = crate::sys::lock(&MODULE_NET_CACHE);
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
    let n = unsafe { RtlCaptureStackBackTrace(1, frames.len() as u32, frames.as_mut_ptr(), std::ptr::null_mut()) } as usize;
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

/// Initializes virtual LAN state (once) if enabled. Safe to call multiple times.
pub fn init() -> bool {
    if !enabled() {
        return false;
    }
    STATE
        .get_or_init(|| {
            let _bypass = BypassGuard::enter();
            let game_key = crate::net::game_key();
            let board = open_board(&game_key);
            let preferred = crate::config::HookConfig::global().player_slot.filter(|&s| (s as usize) < MAX_SLOTS);
            let slot = claim_slot(board.as_ref(), preferred);
            let dir = Identity::default_dir();
            let peer_id = Identity::slot_peer_id(&dir, slot);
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
                snap: Mutex::new((Instant::now() - Duration::from_secs(10), Vec::new())),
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
    let Some(Some(st)) = STATE.get() else { return };
    if let Some(b) = &st.board {
        unregister_from_board(b, st.slot as usize);
    }
    let exts: Vec<Arc<ExtUdp>> = crate::sys::lock(&EXT_UDP).drain().map(|(_, e)| e).collect();
    for e in exts {
        e.dead.store(true, Ordering::Relaxed);
    }
}

/// Syncs `Forwarder` with virtual LAN mode and the current set of same-PC slot `PeerId`s
/// so `Forwarder` presents remote peers in `10.240.0.0/12` and skips duplicate broadcasts
/// to local slots.
pub fn sync_forwarder(f: &Arc<Forwarder>) {
    let Some(Some(st)) = STATE.get() else { return };
    if !f.vlan_mode() {
        f.set_vlan_mode(true);
    }
    let now_ms = START_TIME.get_or_init(Instant::now).elapsed().as_millis() as u64;
    let prev = LAST_FWD_SYNC_MS.load(Ordering::Relaxed);
    if now_ms.saturating_sub(prev) < 500 && prev != 0 {
        return;
    }
    LAST_FWD_SYNC_MS.store(now_ms, Ordering::Relaxed);
    let snap = snapshot_board(st, false);
    let locals: Vec<PeerId> = snap.iter().map(|s| s.peer_id).collect();
    f.set_local_peers(&locals);
}

fn state() -> Option<&'static State> {
    STATE.get()?.as_ref()
}

/// Synthetic RFC-safe hostname used in Public Sessions mode so games that put
/// `gethostname()` into LAN server names don't leak the PC's computer name.
fn public_synthetic_hostname(peer: &PeerId) -> Option<String> {
    if crate::config::HookConfig::global().public != Some(true) {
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
    Some(if clean.is_empty() { format!("player-{}", &peer.hex()[..6]) } else { clean })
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
    use windows_sys::Win32::NetworkManagement::IpHelper::{GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses};
    let mut ips = Vec::new();
    let mut subnets = Vec::new();
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut len = 16384u32;
    let mut buf = vec![0u8; len as usize];
    let call_gaa = |buf: &mut [u8], len: &mut u32| -> u32 {
        match GET_ADAPTERS_ADDRESSES.get() {
            Some(real) => unsafe { real.call(AF_INET as u32, flags, std::ptr::null_mut(), buf.as_mut_ptr().cast(), len) },
            None => unsafe { GetAdaptersAddresses(AF_INET as u32, flags, std::ptr::null_mut(), buf.as_mut_ptr().cast(), len) },
        }
    };
    let mut rc = call_gaa(&mut buf, &mut len);
    if rc == 111 && len > 0 && len <= 1_048_576 {
        buf.resize(len as usize, 0);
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
                    if !ua.Address.lpSockaddr.is_null() && ua.Address.iSockaddrLength >= size_of::<SOCKADDR_IN>() as i32 {
                        let sin = unsafe { &*(ua.Address.lpSockaddr.cast::<SOCKADDR_IN>()) };
                        if sin.sin_family == AF_INET {
                            let ip = Ipv4Addr::from(unsafe { sin.sin_addr.S_un.S_addr }.to_ne_bytes());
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

// --- Shared-memory board operations ---------------------------------------------------

fn fnv1a_hex(s: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn open_board(game_key: &str) -> Option<BoardMapping> {
    let tag = fnv1a_hex(game_key);
    let shm_name = wide(&format!("Local\\peerparty-vlan-{tag}"));
    let mtx_name = wide(&format!("Local\\peerparty-vlan-mtx-{tag}"));
    let mutex = unsafe { CreateMutexW(std::ptr::null(), 0, mtx_name.as_ptr()) };
    if mutex.is_null() || mutex == INVALID_HANDLE_VALUE {
        return None;
    }
    let size = size_of::<VlanBoardShm>() as u32;
    let mapping = unsafe { CreateFileMappingW(INVALID_HANDLE_VALUE, std::ptr::null(), PAGE_READWRITE, 0, size, shm_name.as_ptr()) };
    if mapping.is_null() || mapping == INVALID_HANDLE_VALUE {
        unsafe { CloseHandle(mutex) };
        return None;
    }
    let view = unsafe { MapViewOfFile(mapping, FILE_MAP_ALL_ACCESS, 0, 0, size as usize) };
    if view.Value.is_null() {
        unsafe {
            CloseHandle(mapping);
            CloseHandle(mutex);
        }
        return None;
    }
    let b = BoardMapping { _mapping: mapping, mutex, ptr: view.Value.cast() };
    with_board(&b, |shm| {
        if shm.magic != BOARD_MAGIC || shm.version != BOARD_VERSION {
            unsafe { std::ptr::write_bytes(shm as *mut VlanBoardShm, 0, 1) };
            shm.magic = BOARD_MAGIC;
            shm.version = BOARD_VERSION;
        }
    });
    Some(b)
}

fn with_board<R>(b: &BoardMapping, f: impl FnOnce(&mut VlanBoardShm) -> R) -> Option<R> {
    let w = unsafe { WaitForSingleObject(b.mutex, 200) };
    if w != WAIT_OBJECT_0 && w != WAIT_ABANDONED {
        return None;
    }
    let res = f(unsafe { &mut *b.ptr });
    unsafe { ReleaseMutex(b.mutex) };
    Some(res)
}

fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    if pid == unsafe { GetCurrentProcessId() } {
        return true;
    }
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if h.is_null() {
        return false;
    }
    let mut code = 0u32;
    let ok = unsafe { GetExitCodeProcess(h, &mut code) } != 0 && code == STILL_ACTIVE as u32;
    unsafe { CloseHandle(h) };
    ok
}

fn prune_slot(s: &mut SlotEntry) -> bool {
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

fn claim_slot(board: Option<&BoardMapping>, preferred: Option<u32>) -> u32 {
    if let Some(s) = preferred {
        return s;
    }
    let Some(b) = board else { return 0 };
    with_board(b, |shm| {
        for (i, s) in shm.slots.iter_mut().enumerate() {
            if !prune_slot(s) {
                return i as u32;
            }
        }
        0
    })
    .unwrap_or(0)
}

fn register_in_board(b: &BoardMapping, slot: usize, peer_id: PeerId, virtual_ip: Ipv4Addr, backing_ip: Ipv4Addr) {
    let pid = unsafe { GetCurrentProcessId() };
    with_board(b, |shm| {
        let s = &mut shm.slots[slot];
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

fn unregister_from_board(b: &BoardMapping, slot: usize) {
    let pid = unsafe { GetCurrentProcessId() };
    with_board(b, |shm| {
        let s = &mut shm.slots[slot];
        for p in &mut s.pids {
            if *p == pid {
                *p = 0;
            }
        }
        prune_slot(s);
    });
}

fn board_port_op(st: &State, is_udp: bool, loopback: bool, port: u16, add: bool) {
    if port == 0 {
        return;
    }
    let Some(b) = &st.board else { return };
    with_board(b, |shm| {
        let s = &mut shm.slots[st.slot as usize];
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
        }
    });
    // Force next snapshot read to refresh.
    if let Ok(mut g) = st.snap.lock() {
        g.0 = Instant::now() - Duration::from_secs(10);
    }
}

fn board_mcast_op(st: &State, group: Ipv4Addr, port: u16, add: bool) {
    if port == 0 {
        return;
    }
    let Some(b) = &st.board else { return };
    let g = group.octets();
    with_board(b, |shm| {
        let s = &mut shm.slots[st.slot as usize];
        if add {
            if !s.mcast.iter().any(|e| e.group == g && e.port == port)
                && let Some(empty) = s.mcast.iter_mut().find(|e| e.port == 0)
            {
                *empty = McastEntry { group: g, port, _pad: 0 };
            }
        } else {
            for e in &mut s.mcast {
                if e.group == g && e.port == port {
                    *e = McastEntry::default();
                }
            }
        }
    });
    if let Ok(mut g) = st.snap.lock() {
        g.0 = Instant::now() - Duration::from_secs(10);
    }
}

fn snapshot_board(st: &State, force: bool) -> Vec<SlotSnap> {
    {
        let g = crate::sys::lock(&st.snap);
        if !force && g.0.elapsed() < SNAPSHOT_TTL && !g.1.is_empty() {
            return g.1.clone();
        }
    }
    let Some(b) = &st.board else {
        return vec![SlotSnap {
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
    };
    let fresh = with_board(b, |shm| {
        let mut out = Vec::new();
        for (i, s) in shm.slots.iter_mut().enumerate() {
            let live = s.pids.iter().any(|&p| p != 0) && (i == st.slot as usize || prune_slot(s));
            if !live {
                continue;
            }
            out.push(SlotSnap {
                slot: i,
                peer_id: PeerId(s.peer_id),
                virtual_ip: Ipv4Addr::from(s.virtual_ip),
                backing_ip: Ipv4Addr::from(s.backing_ip),
                udp_ports: s.udp_ports.iter().copied().filter(|&p| p != 0).collect(),
                tcp_ports: s.tcp_ports.iter().copied().filter(|&p| p != 0).collect(),
                loopback_udp_ports: s.loopback_udp_ports.iter().copied().filter(|&p| p != 0).collect(),
                loopback_tcp_ports: s.loopback_tcp_ports.iter().copied().filter(|&p| p != 0).collect(),
                mcast: s.mcast.iter().filter(|e| e.port != 0).map(|e| (Ipv4Addr::from(e.group), e.port)).collect(),
            });
        }
        out
    })
    .unwrap_or_default();
    let mut g = crate::sys::lock(&st.snap);
    g.0 = Instant::now();
    g.1 = fresh.clone();
    fresh
}

// --- Address parsing & helpers --------------------------------------------------------

unsafe fn parse_sa(sa: *const u8, len: i32) -> Option<(SocketAddrV4, bool)> {
    if sa.is_null() || len < 16 {
        return None;
    }
    let b = unsafe { std::slice::from_raw_parts(sa, (len as usize).min(28)) };
    let port = u16::from_be_bytes([b[2], b[3]]);
    match u16::from_le_bytes([b[0], b[1]]) {
        AF_INET => Some((SocketAddrV4::new(Ipv4Addr::new(b[4], b[5], b[6], b[7]), port), false)),
        AF_INET6 if b.len() >= 24 => {
            let a: [u8; 16] = b[8..24].try_into().ok()?;
            let ip6 = std::net::Ipv6Addr::from(a);
            if ip6.is_unspecified() {
                Some((SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port), true))
            } else {
                ip6.to_ipv4_mapped().map(|v4| (SocketAddrV4::new(v4, port), true))
            }
        }
        _ => None,
    }
}

unsafe fn write_sa(sa: *mut u8, addr: SocketAddrV4, v6: bool, len: i32) {
    let n = if v6 { if len >= 28 { 28 } else { 24 } } else { 8 };
    let b = unsafe { std::slice::from_raw_parts_mut(sa, n) };
    b[2..4].copy_from_slice(&addr.port().to_be_bytes());
    if v6 {
        b[8..24].copy_from_slice(&addr.ip().to_ipv6_mapped().octets());
        if n >= 28 {
            b[24..28].copy_from_slice(&0u32.to_ne_bytes());
        }
    } else {
        b[4..8].copy_from_slice(&addr.ip().octets());
    }
}

unsafe fn copy_with_addr(sa: *const u8, len: i32, to: SocketAddrV4, v6: bool) -> [u8; 28] {
    let mut buf = [0u8; 28];
    let n = (len as usize).min(28);
    unsafe {
        std::ptr::copy_nonoverlapping(sa, buf.as_mut_ptr(), n);
        write_sa(buf.as_mut_ptr(), to, v6, n as i32);
    }
    buf
}

fn build_sa(addr: SocketAddrV4, v6: bool) -> ([u8; 28], i32) {
    let mut buf = [0u8; 28];
    if v6 {
        buf[0..2].copy_from_slice(&AF_INET6.to_le_bytes());
        buf[2..4].copy_from_slice(&addr.port().to_be_bytes());
        buf[8..24].copy_from_slice(&addr.ip().to_ipv6_mapped().octets());
        (buf, 28)
    } else {
        buf[0..2].copy_from_slice(&AF_INET.to_le_bytes());
        buf[2..4].copy_from_slice(&addr.port().to_be_bytes());
        buf[4..8].copy_from_slice(&addr.ip().octets());
        (buf, 16)
    }
}

unsafe fn is_udp_socket(s: usize) -> bool {
    let mut t = 0i32;
    let mut n = size_of::<i32>() as i32;
    unsafe { getsockopt(s, SOL_SOCKET, SO_TYPE, (&mut t as *mut i32).cast(), &mut n) == 0 && t == SOCK_DGRAM as i32 }
}

/// Gets the kernel local address of socket `s` (calling the real unhooked `getsockname`).
unsafe fn real_sockname(s: usize) -> Option<(SocketAddrV4, bool)> {
    let mut buf = [0u8; 28];
    let mut len = 28i32;
    let rc = match GETSOCKNAME.get() {
        Some(real) => unsafe { real.call(s, buf.as_mut_ptr(), &mut len) },
        None => unsafe { getsockname(s, buf.as_mut_ptr().cast::<SOCKADDR>(), &mut len) },
    };
    if rc != 0 {
        return None;
    }
    unsafe { parse_sa(buf.as_ptr(), len) }
}

unsafe fn real_bind_addr(s: usize, addr: SocketAddrV4, v6: bool) -> i32 {
    let (buf, len) = build_sa(addr, v6);
    match BIND.get() {
        Some(real) => unsafe { real.call(s, buf.as_ptr(), len) },
        None => unsafe { windows_sys::Win32::Networking::WinSock::bind(s, buf.as_ptr().cast::<SOCKADDR>(), len) },
    }
}

/// Ensures socket `s` is bound to this slot's virtual LAN backing IP (`127.100.0.<slot+1>:0`)
/// before talking to a local virtual LAN peer so the peer sees our distinct IP.
unsafe fn ensure_bound_vlan(s: usize, st: &State, is_udp: bool, v6: bool) -> Option<u16> {
    let existing = crate::sys::lock(&SOCKETS).get(&s).copied();
    match existing {
        Some(SockKind::VlanBound { port, .. }) => return Some(port),
        Some(SockKind::DeferredTcp { v6: dv6 }) => {
            if unsafe { real_bind_addr(s, SocketAddrV4::new(st.backing_ip, 0), dv6) } == 0 {
                let port = unsafe { real_sockname(s) }.map(|(a, _)| a.port()).unwrap_or(0);
                crate::sys::lock(&SOCKETS).insert(s, SockKind::VlanBound { is_udp: false, port, v6: dv6, mcast_loop: false });
                return Some(port);
            }
            return None;
        }
        _ => {}
    }
    if let Some((cur, _)) = unsafe { real_sockname(s) } {
        return Some(cur.port());
    }
    if unsafe { real_bind_addr(s, SocketAddrV4::new(st.backing_ip, 0), v6) } == 0 {
        let port = unsafe { real_sockname(s) }.map(|(a, _)| a.port()).unwrap_or(0);
        crate::sys::lock(&SOCKETS).insert(s, SockKind::VlanBound { is_udp, port, v6, mcast_loop: false });
        if is_udp && port != 0 {
            board_port_op(st, true, false, port, true);
        }
        Some(port)
    } else {
        None
    }
}

/// Flushes a deferred TCP `bind(0.0.0.0:0)` with real `0.0.0.0:0` before connecting to an
/// external host (or `198.18.x.y` via `ipfwd`).
unsafe fn flush_deferred_tcp_external(s: usize) {
    let deferred = {
        let mut m = crate::sys::lock(&SOCKETS);
        match m.get(&s).copied() {
            Some(SockKind::DeferredTcp { v6 }) => {
                m.remove(&s);
                Some(v6)
            }
            _ => None,
        }
    };
    if let Some(v6) = deferred {
        let _ = unsafe { real_bind_addr(s, SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0), v6) };
    }
}

pub fn is_broadcast_or_multicast(ip: Ipv4Addr) -> bool {
    if ip.is_broadcast() || ip.is_multicast() || ip == VLAN_BROADCAST {
        return true;
    }
    state().is_some_and(|st| real_interfaces(st).1.contains(&ip))
}

fn is_real_private_lan(ip: Ipv4Addr) -> bool {
    if fwd::is_vlan_ip(ip) || fwd::is_stand_in(ip) || ip.is_loopback() || ip.is_unspecified() {
        return false;
    }
    ip.is_private() || ip.is_link_local() || (ip.octets()[0] == 100 && ip.octets()[1] & 0xC0 == 64)
}

/// Public Sessions SSRF guard: when Public Sessions is enabled, a virtual-LAN-bound socket
/// refuses unsolicited outbound traffic to real private LAN devices (`192.168.x`, etc.) or
/// arbitrary raw external IPs that were never resolved through DNS.
fn external_allowed_in_public(ip: Ipv4Addr) -> bool {
    if crate::config::HookConfig::global().public != Some(true) {
        return true;
    }
    if is_real_private_lan(ip) {
        return false;
    }
    dns_resolved(ip)
}

// --- Outbound / Inbound hooks shared with ipfwd.rs ------------------------------------

/// What `vlan` decided for a `connect` / `WSAConnect` / `ConnectEx` call.
pub enum ConnectAction {
    /// Leave unchanged (caller may still pass to `ipfwd` or the OS).
    Pass,
    /// Rewrite destination to this buffer (`len.min(28)`).
    Rewrite([u8; 28]),
    /// Refuse with WSA error code (e.g. Public Sessions SSRF guard).
    Refuse(i32),
}

/// Translates `connect` / `WSAConnect` / `ConnectEx` destinations for virtual LAN &
/// per-slot loopback isolation. Runs before `ipfwd` so local split-screen copies talk
/// directly over kernel loopback, while remote PeerParty peers fall through to `ipfwd`.
pub unsafe fn rewrite_connect(s: usize, to: *const u8, len: i32, is_udp: bool) -> ConnectAction {
    let Some(st) = state() else { return ConnectAction::Pass };
    if bypassed() {
        return ConnectAction::Pass;
    }
    let Some((dest, v6)) = (unsafe { parse_sa(to, len) }) else {
        unsafe { flush_deferred_tcp_external(s) };
        return ConnectAction::Pass;
    };
    let ip = *dest.ip();
    let port = dest.port();

    // 1. Virtual LAN address (`10.240.0.0/12`): check local `VlanBoard` first (direct
    //    kernel loopback). If not a local slot, fall through to `ipfwd` for remote peers!
    if fwd::is_vlan_ip(ip) {
        mark_lan_wanted();
        let backing = if ip == st.virtual_ip {
            Some(st.backing_ip)
        } else {
            snapshot_board(st, false)
                .into_iter()
                .find(|e| e.virtual_ip == ip)
                .or_else(|| snapshot_board(st, true).into_iter().find(|e| e.virtual_ip == ip))
                .map(|e| e.backing_ip)
        };
        if let Some(backing) = backing {
            unsafe { ensure_bound_vlan(s, st, is_udp, v6) };
            let buf = unsafe { copy_with_addr(to, len, SocketAddrV4::new(backing, port), v6) };
            return ConnectAction::Rewrite(buf);
        }
        // Not a local slot: remote PeerParty peer -> flush deferred TCP as normal so
        // `ipfwd` can redirect it to its loopback stream listener.
        unsafe { flush_deferred_tcp_external(s) };
        return ConnectAction::Pass;
    }

    // 2. PeerParty `198.18.0.0/15` stand-in -> flush deferred TCP, let `ipfwd` handle.
    if fwd::is_stand_in(ip) {
        unsafe { flush_deferred_tcp_external(s) };
        return ConnectAction::Pass;
    }

    // 3. Explicit loopback (`127.0..span.x.y`):
    if ip.is_loopback() {
        if peerparty_core::own::is_held(!is_udp, port) {
            unsafe { flush_deferred_tcp_external(s) };
            return ConnectAction::Pass;
        }
        if ip == Ipv4Addr::LOCALHOST {
            // 3-way rule for 127.0.0.1:P:
            // (a) Own slot bound 127.0.0.1:P -> own namespaced loopback (internal IPC).
            let snap = snapshot_board(st, false);
            let own_has = snap.iter().find(|e| e.slot == st.slot as usize).is_some_and(|e| {
                if is_udp { e.loopback_udp_ports.contains(&port) } else { e.loopback_tcp_ports.contains(&port) }
            });
            if own_has {
                if let Some(ns) = to_slot_loopback(ip, st.loopback_base, st.loopback_span)
                    && ns != ip
                {
                    unsafe { flush_deferred_tcp_external(s) };
                    let buf = unsafe { copy_with_addr(to, len, SocketAddrV4::new(ns, port), v6) };
                    return ConnectAction::Rewrite(buf);
                }
                unsafe { flush_deferred_tcp_external(s) };
                return ConnectAction::Pass;
            }
            // (b) Another local slot (preferring Slot 0) hosts port P on virtual LAN ->
            //     bind our socket to our backing IP and route to that slot's backing IP so
            //     the host sees us with our unique virtual IP!
            let host_slot = snap
                .iter()
                .filter(|e| if is_udp { e.udp_ports.contains(&port) } else { e.tcp_ports.contains(&port) })
                .min_by_key(|e| e.slot)
                .cloned();
            if let Some(host) = host_slot {
                unsafe { ensure_bound_vlan(s, st, is_udp, v6) };
                note_aliased_peer(s, SocketAddrV4::new(host.backing_ip, port), ip);
                let buf = unsafe { copy_with_addr(to, len, SocketAddrV4::new(host.backing_ip, port), v6) };
                return ConnectAction::Rewrite(buf);
            }
            // (c) Host-PC localhost service (not owned by any slot): untouched!
            unsafe { flush_deferred_tcp_external(s) };
            return ConnectAction::Pass;
        }
        // Non-127.0.0.1 loopback (e.g. 127.0.1.x, 127.3.1.x, 127.3.2.x): always namespace
        // per slot so hardcoded loopback bridges never collide across copies!
        if let Some(ns) = to_slot_loopback(ip, st.loopback_base, st.loopback_span)
            && ns != ip
        {
            unsafe { flush_deferred_tcp_external(s) };
            let buf = unsafe { copy_with_addr(to, len, SocketAddrV4::new(ns, port), v6) };
            return ConnectAction::Rewrite(buf);
        }
        unsafe { flush_deferred_tcp_external(s) };
        return ConnectAction::Pass;
    }

    // 4. PC's real LAN IP: if a local slot owns this port, route to it with our unique IP.
    if real_interfaces(st).0.contains(&ip) && !peerparty_core::own::is_held(!is_udp, port) {
        let snap = snapshot_board(st, false);
        if let Some(host) = snap
            .iter()
            .filter(|e| if is_udp { e.udp_ports.contains(&port) } else { e.tcp_ports.contains(&port) })
            .min_by_key(|e| e.slot)
            .cloned()
        {
            unsafe { ensure_bound_vlan(s, st, is_udp, v6) };
            note_aliased_peer(s, SocketAddrV4::new(host.backing_ip, port), ip);
            let buf = unsafe { copy_with_addr(to, len, SocketAddrV4::new(host.backing_ip, port), v6) };
            return ConnectAction::Rewrite(buf);
        }
    }

    // 5. External IP: flush deferred TCP as normal `0.0.0.0:0` and pass straight to OS.
    //    If a UDP socket was already bound to `backing_ip`, proxy `connect()` through its
    //    companion external UDP socket so `send()`/`recv()` to external servers work too!
    if ip.is_unspecified() {
        unsafe { flush_deferred_tcp_external(s) };
        return ConnectAction::Pass;
    }
    let vlan_bound = match crate::sys::lock(&SOCKETS).get(&s).copied() {
        Some(SockKind::VlanBound { is_udp: bound_udp, port, .. }) => Some((bound_udp, port)),
        _ => None,
    };
    if let Some((bound_udp, local_port)) = vlan_bound {
        if !external_allowed_in_public(ip) {
            crate::log::throttled("vlan public ssrf", 4, |n| {
                log!("vlan: refused external connect from virtual LAN socket while public sessions are on (n={n})");
            });
            return ConnectAction::Refuse(10013); // WSAEACCES
        }
        if bound_udp && is_udp && local_port != 0 {
            if let Some(ext) = get_or_create_ext_udp(s, st.slot, SocketAddrV4::new(st.backing_ip, local_port))
                && let Some(alocal) = ext.connect_alias(dest)
            {
                crate::log::throttled(&format!("vlan ext connect {local_port}"), 2, |n| {
                    log!(
                        "vlan: proxied connected UDP on slot {} port {local_port} via external companion (n={n})",
                        st.slot
                    );
                });
                let buf = unsafe { copy_with_addr(to, len, alocal, v6) };
                return ConnectAction::Rewrite(buf);
            }
        }
    }
    unsafe { flush_deferred_tcp_external(s) };
    ConnectAction::Pass
}

/// What `vlan` decided for an outbound UDP send (`sendto` / `WSASendTo` / `WSASendMsg`).
pub enum UdpSendAction {
    /// Leave unchanged (caller may still check `ipfwd` or OS).
    Pass,
    /// Rewrite single destination to this buffer.
    Rewrite([u8; 28]),
    /// Fan out broadcast/multicast to these local backing targets (from socket `s`, which
    /// is now guaranteed bound to our backing IP). Also returns `local_port` so `ipfwd`
    /// can relay a copy to remote PeerParty peers!
    FanOut { targets: Vec<SocketAddrV4>, v6: bool, local_port: u16, dest: SocketAddrV4 },
    /// Socket `s` is bound to `127.100.0.k` (loopback) and sending to an external IP:
    /// send via the lazy companion external UDP socket instead!
    ExternalVia(Arc<ExtUdp>, SocketAddrV4, bool),
    /// Refuse with WSA error code.
    Refuse(i32),
}

pub unsafe fn plan_udp_send(s: usize, to: *const u8, len: i32) -> UdpSendAction {
    let Some(st) = state() else { return UdpSendAction::Pass };
    unsafe { plan_udp_send_in(st, s, to, len) }
}

unsafe fn plan_udp_send_in(st: &State, s: usize, to: *const u8, len: i32) -> UdpSendAction {
    if bypassed() || is_own_socket(s) {
        return UdpSendAction::Pass;
    }
    let Some((dest, v6)) = (unsafe { parse_sa(to, len) }) else {
        return UdpSendAction::Pass;
    };
    let ip = *dest.ip();
    let port = dest.port();

    // 1. Broadcast or multicast: fan out directly to live local slots on `VlanBoard`!
    if is_broadcast_or_multicast(ip) && !fwd::is_excluded_broadcast(dest) {
        mark_lan_wanted();
        let local_port = unsafe { ensure_bound_vlan(s, st, true, v6) }.unwrap_or(0);
        let mcast_loop = matches!(
            crate::sys::lock(&SOCKETS).get(&s),
            Some(SockKind::VlanBound { mcast_loop: true, .. })
        );
        let snap = snapshot_board(st, false);
        let is_mcast = ip.is_multicast();
        let mut targets = Vec::new();
        for entry in &snap {
            if entry.slot == st.slot as usize && !(is_mcast && mcast_loop) {
                continue;
            }
            let wants = if is_mcast {
                entry.mcast.iter().any(|&(g, p)| g == ip && p == port) || entry.udp_ports.contains(&port)
            } else {
                entry.udp_ports.contains(&port)
            };
            if wants {
                targets.push(SocketAddrV4::new(entry.backing_ip, port));
            }
        }
        return UdpSendAction::FanOut { targets, v6, local_port, dest };
    }

    // 2. Virtual LAN address (`10.240.0.0/12`): check local slots first; if remote, Pass to `ipfwd`.
    if fwd::is_vlan_ip(ip) {
        mark_lan_wanted();
        let target = if ip == st.virtual_ip {
            Some((st.slot as usize, st.backing_ip))
        } else {
            snapshot_board(st, false)
                .into_iter()
                .find(|e| e.virtual_ip == ip)
                .or_else(|| snapshot_board(st, true).into_iter().find(|e| e.virtual_ip == ip))
                .map(|e| (e.slot, e.backing_ip))
        };
        if let Some((target_slot, backing)) = target {
            unsafe { ensure_bound_vlan(s, st, true, v6) };
            if should_log_udp_route(0, target_slot, port) {
                log!("vlan: udp route slot {} -> slot {target_slot} ({ip}:{port} -> {backing}:{port})", st.slot);
            }
            let buf = unsafe { copy_with_addr(to, len, SocketAddrV4::new(backing, port), v6) };
            return UdpSendAction::Rewrite(buf);
        }
        return UdpSendAction::Pass;
    }

    // 3. `198.18.0.0/15` stand-in -> let `ipfwd` handle.
    if fwd::is_stand_in(ip) {
        return UdpSendAction::Pass;
    }

    // 4. Loopback (`127.0..span.x.y`):
    if ip.is_loopback() {
        if peerparty_core::own::is_held(false, port) {
            return UdpSendAction::Pass;
        }
        if ip == Ipv4Addr::LOCALHOST {
            let snap = snapshot_board(st, false);
            let own_has = snap.iter().find(|e| e.slot == st.slot as usize).is_some_and(|e| e.loopback_udp_ports.contains(&port));
            if own_has {
                if let Some(ns) = to_slot_loopback(ip, st.loopback_base, st.loopback_span)
                    && ns != ip
                {
                    let buf = unsafe { copy_with_addr(to, len, SocketAddrV4::new(ns, port), v6) };
                    return UdpSendAction::Rewrite(buf);
                }
                return UdpSendAction::Pass;
            }
            if let Some(host) = snap.iter().filter(|e| e.udp_ports.contains(&port)).min_by_key(|e| e.slot) {
                unsafe { ensure_bound_vlan(s, st, true, v6) };
                note_aliased_peer(s, SocketAddrV4::new(host.backing_ip, port), ip);
                if should_log_udp_route(1, host.slot, port) {
                    log!("vlan: udp route slot {} -> slot {} (127.0.0.1:{port} -> {}:{port})", st.slot, host.slot, host.backing_ip);
                }
                let buf = unsafe { copy_with_addr(to, len, SocketAddrV4::new(host.backing_ip, port), v6) };
                return UdpSendAction::Rewrite(buf);
            }
            return UdpSendAction::Pass;
        }
        if let Some(ns) = to_slot_loopback(ip, st.loopback_base, st.loopback_span)
            && ns != ip
        {
            let buf = unsafe { copy_with_addr(to, len, SocketAddrV4::new(ns, port), v6) };
            return UdpSendAction::Rewrite(buf);
        }
        return UdpSendAction::Pass;
    }

    // 5. PC's real LAN IP: route to owning local slot if any.
    if real_interfaces(st).0.contains(&ip) && !peerparty_core::own::is_held(false, port) {
        let snap = snapshot_board(st, false);
        if let Some(host) = snap.iter().filter(|e| e.udp_ports.contains(&port)).min_by_key(|e| e.slot) {
            unsafe { ensure_bound_vlan(s, st, true, v6) };
            note_aliased_peer(s, SocketAddrV4::new(host.backing_ip, port), ip);
            if should_log_udp_route(2, host.slot, port) {
                log!("vlan: udp route slot {} -> slot {} (lan:{port} -> {}:{port})", st.slot, host.slot, host.backing_ip);
            }
            let buf = unsafe { copy_with_addr(to, len, SocketAddrV4::new(host.backing_ip, port), v6) };
            return UdpSendAction::Rewrite(buf);
        }
    }

    // 6. External IP: if `s` is NOT bound to `backing_ip`, leave untouched (zero overhead!).
    //    If `s` WAS bound to `backing_ip`, route out via a lazy companion OS UDP socket!
    let bound_port = match crate::sys::lock(&SOCKETS).get(&s).copied() {
        Some(SockKind::VlanBound { is_udp: true, port, .. }) => Some(port),
        _ => None,
    };
    let Some(local_port) = bound_port else {
        return UdpSendAction::Pass;
    };
    if !external_allowed_in_public(ip) {
        crate::log::throttled("vlan public udp ssrf", 4, |n| {
            log!("vlan: refused external UDP send from virtual LAN socket while public sessions are on (n={n})");
        });
        return UdpSendAction::Refuse(10013);
    }
    match get_or_create_ext_udp(s, st.slot, SocketAddrV4::new(st.backing_ip, local_port)) {
        Some(ext) => UdpSendAction::ExternalVia(ext, dest, v6),
        None => UdpSendAction::Pass,
    }
}

/// Finds, allocates, or reuses (LRU after `EXT_ALIAS_REUSE_IDLE`) a loopback alias socket
/// for an external sender `from`, updating `by_local` and `EXT_BY_LOCAL` atomically.
fn get_or_alloc_ext_alias(
    aliases: &Mutex<HashMap<SocketAddrV4, ExtAlias>>,
    by_local: &Mutex<HashMap<SocketAddrV4, SocketAddrV4>>,
    from: SocketAddrV4,
    slot: u32,
    pin_connected: bool,
) -> Option<(Arc<UdpSocket>, SocketAddrV4, bool)> {
    let now = Instant::now();
    let mut a = crate::sys::lock(aliases);
    if let Some(e) = a.get_mut(&from) {
        e.last_used = now;
        let was_connected = e.connected;
        if pin_connected {
            e.connected = true;
        }
        return Some((e.sock.clone(), e.local, was_connected));
    }

    // Reuse the least-recently-used idle alias once we hit `MAX_EXT_ALIASES_PER_SOCK` so
    // large server browsers scanning hundreds of servers never starve or leak ports.
    if a.len() >= MAX_EXT_ALIASES_PER_SOCK
        && let Some((old_remote, old_ts)) =
            a.iter().filter(|(_, e)| !e.connected).min_by_key(|(_, e)| e.last_used).map(|(&k, e)| (k, e.last_used))
        && now.duration_since(old_ts) >= EXT_ALIAS_REUSE_IDLE
        && let Some(mut entry) = a.remove(&old_remote)
    {
        entry.last_used = now;
        entry.connected = pin_connected;
        let sock = entry.sock.clone();
        let local = entry.local;
        crate::sys::lock(by_local).insert(local, from);
        crate::sys::lock(&EXT_BY_LOCAL).insert(local, from);
        a.insert(from, entry);
        crate::log::throttled("vlan ext alias reuse", 2, |n| {
            log!("vlan: reused idle external UDP alias on slot {slot} (active={}, n={n})", a.len());
        });
        return Some((sock, local, false));
    }

    if a.len() >= HARD_MAX_EXT_ALIASES_PER_SOCK {
        crate::log::throttled("vlan ext alias full", 4, |n| {
            log!(
                "vlan: external UDP alias table full ({HARD_MAX_EXT_ALIASES_PER_SOCK}) on slot {slot}, dropping reply (n={n})"
            );
        });
        return None;
    }

    let _bypass = BypassGuard::enter();
    let asock = match UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)) {
        Ok(s) => s,
        Err(e) => {
            crate::log::throttled("vlan ext alias bind err", 4, |n| {
                log!("vlan: failed to bind external UDP alias on slot {slot}: {e} (n={n})");
            });
            return None;
        }
    };
    let SocketAddr::V4(alocal) = asock.local_addr().ok()? else { return None };
    let sock = Arc::new(asock);
    let own = peerparty_core::own::udp(alocal.port());
    a.insert(from, ExtAlias { sock: sock.clone(), local: alocal, _own: own, last_used: now, connected: pin_connected });
    crate::sys::lock(by_local).insert(alocal, from);
    crate::sys::lock(&EXT_BY_LOCAL).insert(alocal, from);
    Some((sock, alocal, false))
}

fn get_or_create_ext_udp(s: usize, slot: u32, target: SocketAddrV4) -> Option<Arc<ExtUdp>> {
    if let Some(e) = crate::sys::lock(&EXT_UDP).get(&s) {
        return Some(e.clone());
    }
    let _bypass = BypassGuard::enter();
    let sock = match UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) {
        Ok(s) => s,
        Err(e) => {
            crate::log::throttled("vlan ext bind err", 4, |n| {
                log!("vlan: failed to bind external UDP companion on slot {slot}: {e} (n={n})");
            });
            return None;
        }
    };
    let own_port = sock.local_addr().ok()?.port();
    // Generous recv buffer + suppress Windows ICMP Port Unreachable WSAECONNRESET so
    // bursts of server-browser replies never drop or stall the reader loop.
    unsafe {
        let raw = sock.as_raw_socket() as usize;
        setsockopt(raw, SOL_SOCKET, SO_RCVBUF, (&EXT_UDP_RCVBUF_BYTES as *const i32).cast(), 4);
        let mut off: u32 = 0;
        let mut bytes: u32 = 0;
        WSAIoctl(
            raw,
            SIO_UDP_CONNRESET,
            (&mut off as *mut u32).cast(),
            size_of::<u32>() as u32,
            std::ptr::null_mut(),
            0,
            &mut bytes,
            std::ptr::null_mut(),
            None,
        );
    }
    let _ = sock.set_read_timeout(Some(Duration::from_millis(100)));
    let sock_reader = sock.try_clone().ok()?;
    let dead = Arc::new(AtomicBool::new(false));
    let aliases: Arc<Mutex<HashMap<SocketAddrV4, ExtAlias>>> = Arc::new(Mutex::default());
    let by_local: Arc<Mutex<HashMap<SocketAddrV4, SocketAddrV4>>> = Arc::new(Mutex::default());
    let ext = Arc::new(ExtUdp {
        slot,
        sock,
        dead: dead.clone(),
        aliases: aliases.clone(),
        by_local: by_local.clone(),
    });
    let mut map = crate::sys::lock(&EXT_UDP);
    if let Some(prev) = map.get(&s) {
        return Some(prev.clone());
    }
    map.insert(s, ext.clone());
    drop(map);
    crate::log::throttled(&format!("vlan ext udp {}", target.port()), 2, |n| {
        log!("vlan: external UDP companion for slot {slot} port {} -> ext_port {own_port} (n={n})", target.port());
    });
    let _ = std::thread::Builder::new().name("peerparty-vlan-ext".into()).spawn(move || {
        let _bypass = BypassGuard::enter();
        let _own = peerparty_core::own::udp(own_port);
        let mut buf = vec![0u8; 65536];
        while !dead.load(Ordering::Relaxed) {
            let Ok((n, SocketAddr::V4(from))) = sock_reader.recv_from(&mut buf) else {
                continue;
            };
            if let Some((asock, _, _)) = get_or_alloc_ext_alias(&aliases, &by_local, from, slot, false) {
                let _ = asock.send_to(&buf[..n], target);
            }
        }
        let locals: Vec<SocketAddrV4> = crate::sys::lock(&by_local).keys().copied().collect();
        let mut global = crate::sys::lock(&EXT_BY_LOCAL);
        for l in locals {
            global.remove(&l);
        }
        drop(global);
        crate::sys::lock(&aliases).clear();
    });
    Some(ext)
}

/// Rewrites an inbound peer address (`recvfrom`, `WSARecvFrom`, `WSARecvMsg`, `accept`,
/// `WSAAccept`, `GetAcceptExSockaddrs`, `getpeername`) from a kernel loopback address
/// back into the virtual LAN IP, slot-unshifted loopback IP, or external companion sender.
pub unsafe fn rewrite_inbound_addr(s: usize, sa: *mut u8, salen: *mut i32) {
    let Some(st) = state() else { return };
    if sa.is_null() || salen.is_null() || bypassed() || is_own_socket(s) {
        return;
    }
    let len = unsafe { *salen };
    let Some((src, v6)) = (unsafe { parse_sa(sa, len) }) else { return };
    let ip = *src.ip();

    // 1. Reply from our companion external UDP alias -> restore real external sender.
    if ip == Ipv4Addr::LOCALHOST
        && let Some(ext_from) = crate::sys::lock(&EXT_BY_LOCAL).get(&src).copied()
    {
        unsafe { write_sa(sa, ext_from, v6, len) };
        return;
    }

    // 2. Peer on kernel virtual LAN backing (`127.100.0.1..16`) -> show virtual IP (or
    //    the dialed `127.0.0.1` / real LAN IP if the socket used `ALIASED_PEERS`).
    if let Some(peer_slot) = slot_of_backing(ip) {
        let shown = if let Some(shown_ip) = aliased_peer_ip(s, src) {
            Some(shown_ip)
        } else if peer_slot == st.slot as usize {
            Some(st.virtual_ip)
        } else {
            snapshot_board(st, false)
                .into_iter()
                .find(|e| e.slot == peer_slot)
                .or_else(|| snapshot_board(st, true).into_iter().find(|e| e.slot == peer_slot))
                .map(|e| e.virtual_ip)
        };
        if let Some(shown_ip) = shown {
            unsafe { write_sa(sa, SocketAddrV4::new(shown_ip, src.port()), v6, len) };
            if peer_slot < 32 {
                let bit = 1u32 << (peer_slot as u32);
                if INBOUND_LOGGED.fetch_or(bit, Ordering::Relaxed) & bit == 0 {
                    let shown_label = if fwd::is_vlan_ip(shown_ip) || shown_ip.is_loopback() {
                        format!("{shown_ip}:{}", src.port())
                    } else {
                        redact::lan(SocketAddr::V4(SocketAddrV4::new(shown_ip, src.port())))
                    };
                    log!("vlan: inbound rewrite on slot {} from peer slot {peer_slot} ({src} -> {shown_label})", st.slot);
                }
            }
        }
        return;
    }

    // 3. Slot-namespaced loopback (`127.(base+a).b.c`) -> restore `127.a.b.c`.
    if let Some(orig) = from_slot_loopback(ip, st.loopback_base, st.loopback_span) {
        unsafe { write_sa(sa, SocketAddrV4::new(orig, src.port()), v6, len) };
    }
}

/// Rewrites a local address (`getsockname`, `GetAcceptExSockaddrs`'s `local_sa`).
pub unsafe fn rewrite_local_addr(s: usize, sa: *mut u8, salen: *mut i32) {
    let Some(st) = state() else { return };
    if sa.is_null() || salen.is_null() || bypassed() || is_own_socket(s) {
        return;
    }
    let len = unsafe { *salen };
    let Some((local, v6)) = (unsafe { parse_sa(sa, len) }) else { return };
    let ip = *local.ip();

    if ip == st.backing_ip {
        unsafe { write_sa(sa, SocketAddrV4::new(st.virtual_ip, local.port()), v6, len) };
        return;
    }
    if let Some(orig) = from_slot_loopback(ip, st.loopback_base, st.loopback_span) {
        unsafe { write_sa(sa, SocketAddrV4::new(orig, local.port()), v6, len) };
        return;
    }
    // Common local-IP discovery trick: UDP `connect(8.8.8.8:80)` -> `getsockname()` returns
    // the PC's real LAN IP; return our virtual LAN IP so each copy discovers its own IP!
    if real_interfaces(st).0.contains(&ip) && unsafe { is_udp_socket(s) } {
        unsafe { write_sa(sa, SocketAddrV4::new(st.virtual_ip, local.port()), v6, len) };
    }
}

/// Answers local-hostname lookups (`""` or this PC's hostname / synthetic hostname) with
/// this slot's virtual LAN IP. Called from `dns.rs` (and directly when `dns` is skipped).
pub fn local_dns_ip(host: &str) -> Option<String> {
    let st = state()?;
    let h = host.trim().trim_end_matches('.').to_ascii_lowercase();
    let matches_real = !st.hostname_lower.is_empty()
        && (h == st.hostname_lower || h.strip_prefix(&st.hostname_lower).is_some_and(|r| r.starts_with('.')));
    let matches_synth = st.synthetic_hostname.as_deref().is_some_and(|s| h.eq_ignore_ascii_case(s));
    if matches_real || matches_synth {
        Some(st.virtual_ip.to_string())
    } else {
        None
    }
}

/// Handles `WSAIoctl(SIO_GET_INTERFACE_LIST)` after the real call succeeds, rewriting the
/// first active non-loopback IPv4 interface to this slot's virtual LAN IP/mask/broadcast.
pub unsafe fn fix_interface_list(code: u32, outbuf: *mut u8, returned: *mut u32) {
    if code != SIO_GET_INTERFACE_LIST || outbuf.is_null() || returned.is_null() || bypassed() {
        return;
    }
    let Some(st) = state() else { return };
    #[repr(C)]
    struct SockAddrGen {
        bytes: [u8; 24],
    }
    #[repr(C)]
    struct InterfaceInfo {
        flags: u32,
        addr: SockAddrGen,
        bcast: SockAddrGen,
        mask: SockAddrGen,
    }
    let total = unsafe { *returned } as usize;
    let count = total / size_of::<InterfaceInfo>();
    let slice = unsafe { std::slice::from_raw_parts_mut(outbuf.cast::<InterfaceInfo>(), count) };
    let mut set_primary = false;
    for iface in slice {
        if iface.flags & IFF_LOOPBACK != 0 {
            continue;
        }
        let fam = u16::from_le_bytes([iface.addr.bytes[0], iface.addr.bytes[1]]);
        if fam != AF_INET {
            continue;
        }
        if !set_primary && iface.flags & IFF_UP != 0 {
            iface.addr.bytes[4..8].copy_from_slice(&st.virtual_ip.octets());
            iface.mask.bytes[4..8].copy_from_slice(&VLAN_MASK.octets());
            iface.bcast.bytes[4..8].copy_from_slice(&VLAN_BROADCAST.octets());
            set_primary = true;
        } else if set_primary {
            iface.flags &= !IFF_UP;
        }
    }
}

// --- Winsock detours (`bind`, `listen`, `getsockname`, `setsockopt`, `closesocket`, `gethostname`) ---

type Bind = unsafe extern "system" fn(usize, *const u8, i32) -> i32;
type Listen = unsafe extern "system" fn(usize, i32) -> i32;
type GetSockName = unsafe extern "system" fn(usize, *mut u8, *mut i32) -> i32;
type SetSockOpt = unsafe extern "system" fn(usize, i32, i32, *const u8, i32) -> i32;
type CloseSocket = unsafe extern "system" fn(usize) -> i32;
type GetHostName = unsafe extern "system" fn(*mut u8, i32) -> i32;
type GetHostNameW = unsafe extern "system" fn(*mut u16, i32) -> i32;

static BIND: OnceLock<GenericDetour<Bind>> = OnceLock::new();
static LISTEN: OnceLock<GenericDetour<Listen>> = OnceLock::new();
static GETSOCKNAME: OnceLock<GenericDetour<GetSockName>> = OnceLock::new();
static SETSOCKOPT: OnceLock<GenericDetour<SetSockOpt>> = OnceLock::new();
static CLOSESOCKET: OnceLock<GenericDetour<CloseSocket>> = OnceLock::new();
static GETHOSTNAME: OnceLock<GenericDetour<GetHostName>> = OnceLock::new();
static GETHOSTNAMEW: OnceLock<GenericDetour<GetHostNameW>> = OnceLock::new();

pub fn attach_winsock(exports: &[Export]) -> usize {
    if !enabled() {
        return 0;
    }
    init();
    let mut n = 0;
    n += hook_one(exports, "bind", |a| arm(&BIND, unsafe { std::mem::transmute::<*const (), Bind>(a) }, detour_bind, "bind"));
    n += hook_one(exports, "listen", |a| arm(&LISTEN, unsafe { std::mem::transmute::<*const (), Listen>(a) }, detour_listen, "listen"));
    n += hook_one(exports, "getsockname", |a| {
        arm(&GETSOCKNAME, unsafe { std::mem::transmute::<*const (), GetSockName>(a) }, detour_getsockname, "getsockname")
    });
    n += hook_one(exports, "setsockopt", |a| {
        arm(&SETSOCKOPT, unsafe { std::mem::transmute::<*const (), SetSockOpt>(a) }, detour_setsockopt, "setsockopt")
    });
    n += hook_one(exports, "closesocket", |a| {
        arm(&CLOSESOCKET, unsafe { std::mem::transmute::<*const (), CloseSocket>(a) }, detour_closesocket, "closesocket")
    });
    n += hook_one(exports, "gethostname", |a| {
        arm(&GETHOSTNAME, unsafe { std::mem::transmute::<*const (), GetHostName>(a) }, detour_gethostname, "gethostname")
    });
    n += hook_one(exports, "GetHostNameW", |a| {
        arm(&GETHOSTNAMEW, unsafe { std::mem::transmute::<*const (), GetHostNameW>(a) }, detour_gethostnamew, "GetHostNameW")
    });
    n
}

#[inline(never)]
unsafe extern "system" fn detour_bind(s: usize, name: *const u8, len: i32) -> i32 {
    let real = BIND.get().unwrap();
    if bypassed() {
        return unsafe { real.call(s, name, len) };
    }
    if caller_is_peerparty() {
        note_own_socket(s);
        return unsafe { real.call(s, name, len) };
    }
    // Defensive: overwrite any stale handle-reuse mark when a game thread binds `s`.
    note_socket_owner(s, false);
    let Some(st) = state() else {
        return unsafe { real.call(s, name, len) };
    };
    let Some((addr, v6)) = (unsafe { parse_sa(name, len) }) else {
        return unsafe { real.call(s, name, len) };
    };
    let ip = *addr.ip();
    let port = addr.port();
    let is_udp = unsafe { is_udp_socket(s) };

    // 1. Unspecified (`0.0.0.0` / `[::]`), virtual LAN IP, or PC's real LAN IP:
    //    bind to this slot's kernel backing IP (`127.100.0.<slot+1>`).
    if ip.is_unspecified() || ip == st.virtual_ip || real_interfaces(st).0.contains(&ip) {
        // Defer TCP `bind(0.0.0.0:0)` (ConnectEx prerequisite) until connect/listen so
        // external ConnectEx binds `0.0.0.0:0` normally.
        if !is_udp && ip.is_unspecified() && port == 0 {
            crate::sys::lock(&SOCKETS).insert(s, SockKind::DeferredTcp { v6 });
            return 0;
        }
        mark_lan_wanted();
        let buf = unsafe { copy_with_addr(name, len, SocketAddrV4::new(st.backing_ip, port), v6) };
        let rc = unsafe { real.call(s, buf.as_ptr(), len.min(28)) };
        if rc == 0 {
            let bound_port = if port != 0 { port } else { unsafe { real_sockname(s) }.map(|(a, _)| a.port()).unwrap_or(0) };
            crate::sys::lock(&SOCKETS).insert(s, SockKind::VlanBound { is_udp, port: bound_port, v6, mcast_loop: false });
            board_port_op(st, is_udp, false, bound_port, true);
            crate::log::throttled(&format!("vlan bind {is_udp} {bound_port}"), 2, |n| {
                log!(
                    "vlan: bound {} {ip}:{port} -> {}:{bound_port} (slot {}, n={n})",
                    if is_udp { "udp" } else { "tcp" },
                    st.backing_ip,
                    st.slot
                );
            });
        }
        return rc;
    }

    // 2. Explicit loopback bind (`127.0..span.x.y`): namespace per slot so hardcoded
    //    loopback bridges (`127.0.1.x`, `127.3.1.x`, `127.3.2.x`, `127.0.0.1:fixed`)
    //    never collide across copies!
    if let Some(ns) = to_slot_loopback(ip, st.loopback_base, st.loopback_span) {
        let rc = if ns != ip {
            let buf = unsafe { copy_with_addr(name, len, SocketAddrV4::new(ns, port), v6) };
            unsafe { real.call(s, buf.as_ptr(), len.min(28)) }
        } else {
            unsafe { real.call(s, name, len) }
        };
        if rc == 0 {
            let bound_port = if port != 0 { port } else { unsafe { real_sockname(s) }.map(|(a, _)| a.port()).unwrap_or(0) };
            crate::sys::lock(&SOCKETS).insert(s, SockKind::LoopbackBound { is_udp, orig_ip: ip, port: bound_port });
            if ip == Ipv4Addr::LOCALHOST {
                board_port_op(st, is_udp, true, bound_port, true);
            }
            if ns != ip {
                crate::log::throttled(&format!("vlan lo bind {ip}:{bound_port}"), 2, |n| {
                    log!("vlan: isolated loopback bind {ip}:{bound_port} -> {ns}:{bound_port} (slot {}, n={n})", st.slot);
                });
            }
        }
        return rc;
    }

    unsafe { real.call(s, name, len) }
}

/// Binds a `DeferredTcp` socket onto `backing_ip:0` and promotes its `SOCKETS` entry
/// to `VlanBound`. Drops `SOCKETS` before calling WinSock or updating the map.
unsafe fn materialize_deferred_tcp(s: usize, backing_ip: Ipv4Addr) -> Option<Result<u16, i32>> {
    let v6 = match crate::sys::lock(&SOCKETS).get(&s).copied() {
        Some(SockKind::DeferredTcp { v6 }) => v6,
        _ => return None,
    };
    let rc = unsafe { real_bind_addr(s, SocketAddrV4::new(backing_ip, 0), v6) };
    if rc != 0 {
        return Some(Err(rc));
    }
    let port = unsafe { real_sockname(s) }.map(|(a, _)| a.port()).unwrap_or(0);
    let mut map = crate::sys::lock(&SOCKETS);
    if matches!(map.get(&s), Some(SockKind::DeferredTcp { .. })) {
        map.insert(s, SockKind::VlanBound { is_udp: false, port, v6, mcast_loop: false });
    }
    Some(Ok(port))
}

#[inline(never)]
unsafe extern "system" fn detour_listen(s: usize, backlog: i32) -> i32 {
    let real = LISTEN.get().unwrap();
    if !caller_is_peerparty()
        && let Some(st) = state()
    {
        if let Some(res) = unsafe { materialize_deferred_tcp(s, st.backing_ip) } {
            match res {
                Ok(port) => {
                    mark_lan_wanted();
                    board_port_op(st, false, false, port, true);
                }
                Err(rc) => return rc,
            }
        } else {
            let bound_port = match crate::sys::lock(&SOCKETS).get(&s).copied() {
                Some(SockKind::VlanBound { is_udp: false, port, .. }) if port != 0 => Some(port),
                _ => None,
            };
            if let Some(port) = bound_port {
                mark_lan_wanted();
                board_port_op(st, false, false, port, true);
            }
        }
    }
    unsafe { real.call(s, backlog) }
}

#[inline(never)]
unsafe extern "system" fn detour_getsockname(s: usize, name: *mut u8, namelen: *mut i32) -> i32 {
    let real = GETSOCKNAME.get().unwrap();
    if caller_is_peerparty() {
        return unsafe { real.call(s, name, namelen) };
    }
    if let Some(st) = state() {
        let _ = unsafe { materialize_deferred_tcp(s, st.backing_ip) };
    }
    let rc = unsafe { real.call(s, name, namelen) };
    if rc == 0 {
        unsafe { rewrite_local_addr(s, name, namelen) };
    }
    rc
}

#[inline(never)]
unsafe extern "system" fn detour_setsockopt(s: usize, level: i32, optname: i32, optval: *const u8, optlen: i32) -> i32 {
    let real = SETSOCKOPT.get().unwrap();
    if caller_is_peerparty() {
        return unsafe { real.call(s, level, optname, optval, optlen) };
    }
    let Some(st) = state() else {
        return unsafe { real.call(s, level, optname, optval, optlen) };
    };
    let vlan_port = match crate::sys::lock(&SOCKETS).get(&s).copied() {
        Some(SockKind::VlanBound { is_udp: true, port, .. }) => Some(port),
        _ => None,
    };
    if let Some(port) = vlan_port {
        if level == IPPROTO_IP {
            // `ip_mreq`: `{ imr_multiaddr: in_addr, imr_interface: in_addr }` (8 bytes).
            if (optname == IP_ADD_MEMBERSHIP || optname == IP_DROP_MEMBERSHIP) && !optval.is_null() && optlen >= 8 {
                let b = unsafe { std::slice::from_raw_parts(optval, 8) };
                let group = Ipv4Addr::new(b[0], b[1], b[2], b[3]);
                let add = optname == IP_ADD_MEMBERSHIP;
                board_mcast_op(st, group, port, add);
                mark_lan_wanted();
                crate::log::throttled(&format!("vlan mcast {group}:{port}"), 2, |n| {
                    log!("vlan: {} multicast {group}:{port} on slot {} (n={n})", if add { "joined" } else { "left" }, st.slot);
                });
                return 0;
            }
            if optname == IP_MULTICAST_IF && !optval.is_null() && optlen >= 4 {
                let b = unsafe { std::slice::from_raw_parts(optval, 4) };
                let ip = Ipv4Addr::new(b[0], b[1], b[2], b[3]);
                if ip == st.virtual_ip {
                    let backing = st.backing_ip.octets();
                    let _ = unsafe { real.call(s, level, optname, backing.as_ptr(), 4) };
                    return 0;
                }
            }
            if optname == IP_MULTICAST_LOOP && !optval.is_null() && optlen >= 1 {
                let on = unsafe { *optval } != 0;
                if let Some(SockKind::VlanBound { mcast_loop, .. }) = crate::sys::lock(&SOCKETS).get_mut(&s) {
                    *mcast_loop = on;
                }
            }
        }
        if level == SOL_SOCKET && optname == SO_BROADCAST {
            mark_lan_wanted();
        }
    }
    unsafe { real.call(s, level, optname, optval, optlen) }
}

#[inline(never)]
unsafe extern "system" fn detour_closesocket(s: usize) -> i32 {
    let real = CLOSESOCKET.get().unwrap();
    // Always clear `OWN_SOCKETS` even when bypassed so recycled Windows SOCKET handles
    // never linger as own sockets.
    crate::sys::lock(&OWN_SOCKETS).remove(&s);
    if bypassed() {
        return unsafe { real.call(s) };
    }
    crate::sys::lock(&ALIASED_PEERS).remove(&s);
    if let Some(st) = state() {
        let removed = {
            let mut m = crate::sys::lock(&SOCKETS);
            let k = m.remove(&s);
            let still_held = match k {
                Some(SockKind::VlanBound { is_udp, port, .. }) => m
                    .values()
                    .any(|v| matches!(v, SockKind::VlanBound { is_udp: u, port: p, .. } if *u == is_udp && *p == port)),
                Some(SockKind::LoopbackBound { is_udp, orig_ip, port }) if orig_ip == Ipv4Addr::LOCALHOST => m
                    .values()
                    .any(|v| matches!(v, SockKind::LoopbackBound { is_udp: u, orig_ip: ip, port: p } if *u == is_udp && *ip == Ipv4Addr::LOCALHOST && *p == port)),
                _ => true,
            };
            k.filter(|_| !still_held)
        };
        if let Some(kind) = removed {
            match kind {
                SockKind::VlanBound { is_udp, port, .. } => board_port_op(st, is_udp, false, port, false),
                SockKind::LoopbackBound { is_udp, orig_ip, port } if orig_ip == Ipv4Addr::LOCALHOST => {
                    board_port_op(st, is_udp, true, port, false);
                }
                _ => {}
            }
        }
        // Release `EXT_UDP` lock before dropping `ext`: `ExtUdp` owns a `UdpSocket` whose
        // `Drop` calls `closesocket`, which would deadlock if `EXT_UDP` were still held.
        let ext = crate::sys::lock(&EXT_UDP).remove(&s);
        if let Some(ext) = ext {
            ext.dead.store(true, Ordering::Relaxed);
            let _bypass = BypassGuard::enter();
            drop(ext);
        }
    }
    unsafe { real.call(s) }
}

#[inline(never)]
unsafe extern "system" fn detour_gethostname(name: *mut u8, namelen: i32) -> i32 {
    let real = GETHOSTNAME.get().unwrap();
    if !caller_is_peerparty()
        && let Some(st) = state()
        && let Some(synth) = st.synthetic_hostname.as_deref()
        && !name.is_null()
        && namelen > 0
    {
        let bytes = synth.as_bytes();
        if bytes.len() + 1 <= namelen as usize {
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), name, bytes.len());
                *name.add(bytes.len()) = 0;
            }
            return 0;
        }
    }
    unsafe { real.call(name, namelen) }
}

#[inline(never)]
unsafe extern "system" fn detour_gethostnamew(name: *mut u16, namelen: i32) -> i32 {
    let real = GETHOSTNAMEW.get().unwrap();
    if !caller_is_peerparty()
        && let Some(st) = state()
        && let Some(synth) = st.synthetic_hostname.as_deref()
        && !name.is_null()
        && namelen > 0
    {
        let w: Vec<u16> = synth.encode_utf16().collect();
        if w.len() + 1 <= namelen as usize {
            unsafe {
                std::ptr::copy_nonoverlapping(w.as_ptr(), name, w.len());
                *name.add(w.len()) = 0;
            }
            return 0;
        }
    }
    unsafe { real.call(name, namelen) }
}

// --- iphlpapi.dll adapter enumeration hooks -------------------------------------------

type GetAdaptersAddressesFn = unsafe extern "system" fn(u32, u32, *mut core::ffi::c_void, *mut IP_ADAPTER_ADDRESSES_LH, *mut u32) -> u32;
type GetAdaptersInfoFn = unsafe extern "system" fn(*mut IP_ADAPTER_INFO, *mut u32) -> u32;
type GetIpAddrTableFn = unsafe extern "system" fn(*mut MIB_IPADDRTABLE, *mut u32, i32) -> u32;

static GET_ADAPTERS_ADDRESSES: OnceLock<GenericDetour<GetAdaptersAddressesFn>> = OnceLock::new();
static GET_ADAPTERS_INFO: OnceLock<GenericDetour<GetAdaptersInfoFn>> = OnceLock::new();
static GET_IP_ADDR_TABLE: OnceLock<GenericDetour<GetIpAddrTableFn>> = OnceLock::new();

pub fn attach_iphlpapi(exports: &[Export]) -> usize {
    if !enabled() {
        return 0;
    }
    init();
    let mut n = 0;
    n += hook_one(exports, "GetAdaptersAddresses", |a| {
        arm(&GET_ADAPTERS_ADDRESSES, unsafe { std::mem::transmute::<*const (), GetAdaptersAddressesFn>(a) }, detour_get_adapters_addresses, "GetAdaptersAddresses")
    });
    n += hook_one(exports, "GetAdaptersInfo", |a| {
        arm(&GET_ADAPTERS_INFO, unsafe { std::mem::transmute::<*const (), GetAdaptersInfoFn>(a) }, detour_get_adapters_info, "GetAdaptersInfo")
    });
    n += hook_one(exports, "GetIpAddrTable", |a| {
        arm(&GET_IP_ADDR_TABLE, unsafe { std::mem::transmute::<*const (), GetIpAddrTableFn>(a) }, detour_get_ip_addr_table, "GetIpAddrTable")
    });
    n
}

fn write_ip_str(dst: &mut [i8; 16], ip: Ipv4Addr) {
    let s = ip.to_string();
    let b = s.as_bytes();
    let n = b.len().min(15);
    dst.fill(0);
    for i in 0..n {
        dst[i] = b[i] as i8;
    }
}

#[inline(never)]
unsafe extern "system" fn detour_get_adapters_addresses(
    family: u32,
    flags: u32,
    reserved: *mut core::ffi::c_void,
    buf: *mut IP_ADAPTER_ADDRESSES_LH,
    size: *mut u32,
) -> u32 {
    let real = GET_ADAPTERS_ADDRESSES.get().unwrap();
    let rc = unsafe { real.call(family, flags, reserved, buf, size) };
    if rc != 0 || buf.is_null() || caller_is_peerparty() {
        return rc;
    }
    let Some(st) = state() else { return rc };
    let err = unsafe { GetLastError() };
    let wsa = unsafe { WSAGetLastError() };
    let mut primary_done = false;
    let mut p = buf;
    while !p.is_null() {
        let a = unsafe { &mut *p };
        if a.IfType != IF_TYPE_SOFTWARE_LOOPBACK {
            let mut has_v4 = false;
            let mut u = a.FirstUnicastAddress;
            while !u.is_null() {
                let ua = unsafe { &mut *u };
                if !ua.Address.lpSockaddr.is_null() && ua.Address.iSockaddrLength >= size_of::<SOCKADDR_IN>() as i32 {
                    let sin = unsafe { &mut *(ua.Address.lpSockaddr.cast::<SOCKADDR_IN>()) };
                    if sin.sin_family == AF_INET {
                        has_v4 = true;
                        if !primary_done && a.OperStatus == IF_OPER_STATUS_UP {
                            sin.sin_addr = IN_ADDR {
                                S_un: windows_sys::Win32::Networking::WinSock::IN_ADDR_0 {
                                    S_addr: u32::from_ne_bytes(st.virtual_ip.octets()),
                                },
                            };
                            ua.OnLinkPrefixLength = 12;
                        }
                    }
                }
                u = ua.Next;
            }
            if has_v4 {
                if !primary_done && a.OperStatus == IF_OPER_STATUS_UP {
                    a.PhysicalAddress[..6].copy_from_slice(&st.virtual_mac);
                    a.PhysicalAddressLength = 6;
                    let mut gw = a.FirstGatewayAddress;
                    while !gw.is_null() {
                        let g = unsafe { &mut *gw };
                        if !g.Address.lpSockaddr.is_null() && g.Address.iSockaddrLength >= size_of::<SOCKADDR_IN>() as i32 {
                            let sin = unsafe { &mut *(g.Address.lpSockaddr.cast::<SOCKADDR_IN>()) };
                            if sin.sin_family == AF_INET {
                                sin.sin_addr = IN_ADDR {
                                    S_un: windows_sys::Win32::Networking::WinSock::IN_ADDR_0 {
                                        S_addr: u32::from_ne_bytes(VLAN_GATEWAY.octets()),
                                    },
                                };
                            }
                        }
                        gw = g.Next;
                    }
                    primary_done = true;
                } else if primary_done && a.OperStatus == IF_OPER_STATUS_UP {
                    a.OperStatus = IF_OPER_STATUS_DOWN;
                }
            }
        }
        p = a.Next;
    }
    unsafe {
        SetLastError(err);
        WSASetLastError(wsa);
    }
    rc
}

#[inline(never)]
unsafe extern "system" fn detour_get_adapters_info(buf: *mut IP_ADAPTER_INFO, size: *mut u32) -> u32 {
    let real = GET_ADAPTERS_INFO.get().unwrap();
    let rc = unsafe { real.call(buf, size) };
    if rc != 0 || buf.is_null() || caller_is_peerparty() {
        return rc;
    }
    let Some(st) = state() else { return rc };
    let mut p = buf;
    while !p.is_null() {
        let a = unsafe { &mut *p };
        if a.Type != IF_TYPE_SOFTWARE_LOOPBACK {
            write_ip_str(&mut a.IpAddressList.IpAddress.String, st.virtual_ip);
            write_ip_str(&mut a.IpAddressList.IpMask.String, VLAN_MASK);
            write_ip_str(&mut a.GatewayList.IpAddress.String, VLAN_GATEWAY);
            a.Address[..6].copy_from_slice(&st.virtual_mac);
            a.AddressLength = 6;
            break;
        }
        p = a.Next;
    }
    rc
}

#[inline(never)]
unsafe extern "system" fn detour_get_ip_addr_table(table: *mut MIB_IPADDRTABLE, size: *mut u32, order: i32) -> u32 {
    let real = GET_IP_ADDR_TABLE.get().unwrap();
    let rc = unsafe { real.call(table, size, order) };
    if rc != 0 || table.is_null() || caller_is_peerparty() {
        return rc;
    }
    let Some(st) = state() else { return rc };
    let count = unsafe { (*table).dwNumEntries } as usize;
    let rows = unsafe { std::slice::from_raw_parts_mut((*table).table.as_mut_ptr(), count) };
    let mut done = false;
    for r in rows {
        let ip = Ipv4Addr::from(r.dwAddr.to_ne_bytes());
        if ip.is_loopback() || ip.is_unspecified() {
            continue;
        }
        if !done {
            r.dwAddr = u32::from_ne_bytes(st.virtual_ip.octets());
            r.dwMask = u32::from_ne_bytes(VLAN_MASK.octets());
            done = true;
        }
    }
    rc
}

fn hook_one(exports: &[Export], name: &str, install: impl FnOnce(*const ()) -> bool) -> usize {
    crate::sys::detour::hook_one(exports, "vlan", name, install)
}

fn arm<T>(slot: &OnceLock<GenericDetour<T>>, target: T, detour: T, label: &str) -> bool
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    crate::sys::detour::arm(slot, target, detour, "vlan", label)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_loopback_namespaces_are_bijective_and_disjoint() {
        let mut seen = HashSet::new();
        for slot in 0..MAX_SLOTS as u32 {
            let (base, span) = slot_loopback_range(slot);
            assert!(span >= 4);
            for a in 0..span {
                let second = base + a;
                assert!(seen.insert(second), "collision at 127.{second}.x.y for slot {slot}");
                assert!(!(80..=95).contains(&second), "must not overlap PeerParty HTTPS range");
                assert_ne!(second, 100, "must not overlap virtual LAN backing range");
                let orig = Ipv4Addr::new(127, a, 1, 5);
                let shifted = to_slot_loopback(orig, base, span).unwrap();
                assert_eq!(shifted, Ipv4Addr::new(127, second, 1, 5));
                if slot == 0 {
                    assert_eq!(shifted, orig);
                    assert_eq!(from_slot_loopback(shifted, base, span), None);
                } else {
                    assert_eq!(from_slot_loopback(shifted, base, span), Some(orig));
                }
            }
            // PeerParty's own HTTPS address is never shifted.
            assert_eq!(to_slot_loopback(Ipv4Addr::new(127, 80, 1, 2), base, span), None);
        }
    }

    #[test]
    fn backing_addresses_round_trip_to_slots() {
        for slot in 0..MAX_SLOTS as u32 {
            let ip = backing_for_slot(slot);
            assert!(fwd::is_vlan_backing(ip));
            assert_eq!(slot_of_backing(ip), Some(slot as usize));
        }
        assert_eq!(slot_of_backing(Ipv4Addr::new(127, 100, 0, 0)), None);
        assert_eq!(slot_of_backing(Ipv4Addr::new(127, 100, 0, 17)), None);
        assert_eq!(slot_of_backing(Ipv4Addr::LOCALHOST), None);
    }

    #[test]
    fn four_slots_bind_same_port_and_exchange_packets_with_distinct_ips() {
        // Real Windows kernel loopback proof: four sockets bind the exact same port on
        // 127.100.0.1..4 simultaneously without SO_REUSEADDR, and a host on slot 0 sees
        // three distinct peer IPs (127.100.0.2, .3, .4) instead of colliding on one IP.
        let probe = UdpSocket::bind(SocketAddrV4::new(backing_for_slot(0), 0)).unwrap();
        let port = probe.local_addr().unwrap().port();
        let mut socks = vec![probe];
        for slot in 1..4u32 {
            let s = UdpSocket::bind(SocketAddrV4::new(backing_for_slot(slot), port))
                .expect("each slot binds the exact same port on its own backing IP");
            s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            socks.push(s);
        }
        socks[0].set_read_timeout(Some(Duration::from_secs(2))).unwrap();

        // Players 2, 3, 4 each send to Player 1 on the same port.
        let host_addr = SocketAddrV4::new(backing_for_slot(0), port);
        for slot in 1..4usize {
            socks[slot].send_to(format!("p{}", slot + 1).as_bytes(), host_addr).unwrap();
        }
        let mut senders = HashSet::new();
        let mut buf = [0u8; 32];
        for _ in 0..3 {
            let (n, SocketAddr::V4(from)) = socks[0].recv_from(&mut buf).unwrap() else { panic!() };
            let slot = slot_of_backing(*from.ip()).expect("distinct backing IP per player");
            assert_eq!(&buf[..n], format!("p{}", slot + 1).as_bytes());
            senders.insert(*from.ip());
        }
        assert_eq!(senders.len(), 3, "all three joining players have distinct source IPs");
    }

    #[test]
    fn slot_loopback_bridges_isolate_identical_hardcoded_ports() {
        // Four copies each bind a hardcoded 127.3.1.2:P internal bridge on their slot's
        // shifted loopback address simultaneously with zero port collisions.
        let hardcoded = Ipv4Addr::new(127, 3, 1, 2);
        let (b0, s0) = slot_loopback_range(0);
        let first = UdpSocket::bind(SocketAddrV4::new(to_slot_loopback(hardcoded, b0, s0).unwrap(), 0)).unwrap();
        let port = first.local_addr().unwrap().port();
        let mut socks = vec![first];
        for slot in 1..4u32 {
            let (base, span) = slot_loopback_range(slot);
            let shifted = to_slot_loopback(hardcoded, base, span).unwrap();
            let sock = UdpSocket::bind(SocketAddrV4::new(shifted, port))
                .expect("shifted loopback bridge binds identical port cleanly");
            socks.push(sock);
        }
        assert_eq!(socks.len(), 4);
    }

    #[test]
    fn shared_memory_vlan_board_tracks_multiple_slots_and_ports() {
        let key = format!("test-vlan-board-{}", std::process::id());
        let b = open_board(&key).expect("shared memory board");
        let p0 = PeerId([1; 16]);
        let p1 = PeerId([2; 16]);
        register_in_board(&b, 0, p0, redact::vlan_ip(&p0.0), backing_for_slot(0));
        register_in_board(&b, 1, p1, redact::vlan_ip(&p1.0), backing_for_slot(1));
        with_board(&b, |shm| {
            shm.slots[0].udp_ports[0] = 11774;
            shm.slots[1].udp_ports[0] = 11774;
            shm.slots[1].mcast[0] = McastEntry { group: [224, 0, 2, 60], port: 4445, _pad: 0 };
        });
        let found = with_board(&b, |shm| {
            (
                shm.slots[0].virtual_ip,
                shm.slots[1].virtual_ip,
                shm.slots[0].udp_ports[0],
                shm.slots[1].mcast[0].port,
            )
        })
        .unwrap();
        assert_eq!(Ipv4Addr::from(found.0), redact::vlan_ip(&p0.0));
        assert_eq!(Ipv4Addr::from(found.1), redact::vlan_ip(&p1.0));
        assert_eq!(found.2, 11774);
        assert_eq!(found.3, 4445);
        unregister_from_board(&b, 0);
        unregister_from_board(&b, 1);
    }

    #[test]
    fn aliased_peer_does_not_overwrite_vlan_bound_socket() {
        let fake_sock = 0x7FFF_0001usize;
        let host_a = SocketAddrV4::new(backing_for_slot(0), 11774);
        let host_b = SocketAddrV4::new(backing_for_slot(0), 11775);
        crate::sys::lock(&SOCKETS).insert(fake_sock, SockKind::VlanBound { is_udp: true, port: 61818, v6: false, mcast_loop: false });
        note_aliased_peer(fake_sock, host_a, Ipv4Addr::LOCALHOST);

        // Socket must still be tracked as VlanBound so subsequent external server queries
        // on the same socket still route via ExtUdp.
        assert_eq!(
            crate::sys::lock(&SOCKETS).get(&fake_sock).copied(),
            Some(SockKind::VlanBound { is_udp: true, port: 61818, v6: false, mcast_loop: false })
        );
        assert_eq!(aliased_peer_ip(fake_sock, host_a), Some(Ipv4Addr::LOCALHOST));
        assert_eq!(aliased_peer_ip(fake_sock, host_b), None);

        crate::sys::lock(&SOCKETS).remove(&fake_sock);
        crate::sys::lock(&ALIASED_PEERS).remove(&fake_sock);
    }

    #[test]
    fn ext_udp_aliases_scale_past_32_and_reuse_idle_entries() {
        let aliases: Mutex<HashMap<SocketAddrV4, ExtAlias>> = Mutex::default();
        let by_local: Mutex<HashMap<SocketAddrV4, SocketAddrV4>> = Mutex::default();
        let mut locals = Vec::new();
        // Verify a server browser querying >32 distinct external servers gets distinct aliases.
        for i in 0..80u16 {
            let remote = SocketAddrV4::new(Ipv4Addr::new(198, 51, 100, (i % 200) as u8 + 1), 27015 + i);
            let (_, local, connected) = get_or_alloc_ext_alias(&aliases, &by_local, remote, 1, false).expect("alias allocated");
            assert!(!connected);
            assert_eq!(crate::sys::lock(&EXT_BY_LOCAL).get(&local).copied(), Some(remote));
            locals.push(local);
        }
        assert_eq!(crate::sys::lock(&aliases).len(), 80);

        // Clean up global EXT_BY_LOCAL entries created by this test.
        let mut global = crate::sys::lock(&EXT_BY_LOCAL);
        for l in locals {
            global.remove(&l);
        }
    }

    #[test]
    fn overlapped_sink_is_bound_and_registered_as_own() {
        let addr = overlapped_sink_addr().expect("sink bound");
        assert_eq!(*addr.ip(), Ipv4Addr::LOCALHOST);
        assert!(peerparty_core::own::is_held(false, addr.port()));
    }

    #[test]
    fn deferred_tcp_getsockname_materializes_without_deadlocking() {
        use windows_sys::Win32::Networking::WinSock::{INVALID_SOCKET, IPPROTO_TCP, SOCK_STREAM, closesocket, socket};

        // Ensure WinSock is initialized via std::net.
        let _wsa = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
        let s = unsafe { socket(AF_INET as i32, SOCK_STREAM as i32, IPPROTO_TCP) };
        assert_ne!(s, INVALID_SOCKET);
        struct Guard(usize);
        impl Drop for Guard {
            fn drop(&mut self) {
                crate::sys::lock(&SOCKETS).remove(&self.0);
                unsafe { closesocket(self.0) };
            }
        }
        let _guard = Guard(s);

        // Simulate deferred TCP `bind(0.0.0.0:0)` followed by `getsockname()`.
        let backing = backing_for_slot(0);
        crate::sys::lock(&SOCKETS).insert(s, SockKind::DeferredTcp { v6: false });

        let port = unsafe { materialize_deferred_tcp(s, backing) }
            .expect("deferred TCP socket should materialize")
            .expect("backing bind should succeed");
        assert_ne!(port, 0);
        assert_eq!(
            crate::sys::lock(&SOCKETS).get(&s).copied(),
            Some(SockKind::VlanBound { is_udp: false, port, v6: false, mcast_loop: false })
        );
        assert_eq!(unsafe { real_sockname(s) }, Some((SocketAddrV4::new(backing, port), false)));
        // Subsequent call sees `VlanBound`, not `DeferredTcp`.
        assert_eq!(unsafe { materialize_deferred_tcp(s, backing) }, None);
    }

    #[test]
    fn deferred_tcp_listen_materializes_and_accepts_connections() {
        use std::net::TcpStream;
        use windows_sys::Win32::Networking::WinSock::{INVALID_SOCKET, IPPROTO_TCP, SOCK_STREAM, closesocket, listen, socket};

        let _wsa = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
        let s = unsafe { socket(AF_INET as i32, SOCK_STREAM as i32, IPPROTO_TCP) };
        assert_ne!(s, INVALID_SOCKET);
        struct Guard(usize);
        impl Drop for Guard {
            fn drop(&mut self) {
                crate::sys::lock(&SOCKETS).remove(&self.0);
                unsafe { closesocket(self.0) };
            }
        }
        let _guard = Guard(s);

        // Simulate deferred TCP `bind(0.0.0.0:0)` followed by `listen()`.
        let backing = backing_for_slot(1);
        crate::sys::lock(&SOCKETS).insert(s, SockKind::DeferredTcp { v6: false });

        let port = unsafe { materialize_deferred_tcp(s, backing) }
            .expect("deferred TCP socket should materialize")
            .expect("backing bind should succeed");
        assert_ne!(port, 0);
        assert_eq!(
            crate::sys::lock(&SOCKETS).get(&s).copied(),
            Some(SockKind::VlanBound { is_udp: false, port, v6: false, mcast_loop: false })
        );
        assert_eq!(unsafe { listen(s, 1) }, 0, "listen succeeds on materialized socket");

        let client = TcpStream::connect_timeout(&SocketAddr::V4(SocketAddrV4::new(backing, port)), Duration::from_secs(2));
        assert!(client.is_ok(), "TCP client connects to materialized listener on {backing}:{port}");
    }

    #[test]
    fn peer_and_vlan_ip_helpers_resolve_self_and_board_slots() {
        let key = format!("test-vlan-lookup-{}", std::process::id());
        let b = open_board(&key).expect("shared memory board");
        let p0 = PeerId([0x11; 16]);
        let p1 = PeerId([0x22; 16]);
        let p2 = PeerId([0x33; 16]);
        let vip0 = redact::vlan_ip(&p0.0);
        let vip1 = redact::vlan_ip(&p1.0);
        let vip2 = redact::vlan_ip(&p2.0);
        register_in_board(&b, 0, p0, vip0, backing_for_slot(0));
        register_in_board(&b, 1, p1, vip1, backing_for_slot(1));

        let st = State {
            slot: 0,
            peer_id: p0,
            virtual_ip: vip0,
            virtual_mac: redact::vlan_mac(&p0.0),
            backing_ip: backing_for_slot(0),
            loopback_base: 0,
            loopback_span: 16,
            hostname_lower: String::new(),
            synthetic_hostname: None,
            real_ifaces: OnceLock::new(),
            board: Some(b),
            snap: Mutex::new((Instant::now() - Duration::from_secs(10), Vec::new())),
        };

        // Self lookup works directly from State.
        assert_eq!(peer_for_vlan_ip_in(&st, vip0), Some(p0));
        assert_eq!(vlan_ip_for_peer_in(&st, p0), Some(vip0));
        // Peer slot lookup resolves via shared-memory board.
        assert_eq!(peer_for_vlan_ip_in(&st, vip1), Some(p1));
        assert_eq!(vlan_ip_for_peer_in(&st, p1), Some(vip1));
        // Newly joined slot after cached snapshot is still found via `force = true` fallback.
        register_in_board(st.board.as_ref().unwrap(), 2, p2, vip2, backing_for_slot(2));
        assert_eq!(peer_for_vlan_ip_in(&st, vip2), Some(p2));
        assert_eq!(vlan_ip_for_peer_in(&st, p2), Some(vip2));
        // Non-VLAN or unknown addresses return None.
        assert_eq!(peer_for_vlan_ip_in(&st, Ipv4Addr::LOCALHOST), None);
        assert_eq!(peer_for_vlan_ip_in(&st, Ipv4Addr::new(10, 240, 250, 250)), None);
        assert_eq!(vlan_ip_for_peer_in(&st, PeerId([0x99; 16])), None);

        let b = st.board.as_ref().unwrap();
        unregister_from_board(b, 0);
        unregister_from_board(b, 1);
        unregister_from_board(b, 2);
    }

    #[test]
    fn own_socket_skips_vlan_udp_rewrite_for_local_slot_vlan_ip() {
        use std::os::windows::io::AsRawSocket;

        let key = format!("test-vlan-own-udp-{}", std::process::id());
        let b = open_board(&key).expect("shared memory board");
        let p0 = PeerId([0x41; 16]);
        let p1 = PeerId([0x42; 16]);
        let vip0 = redact::vlan_ip(&p0.0);
        let vip1 = redact::vlan_ip(&p1.0);
        let backing1 = backing_for_slot(1);
        register_in_board(&b, 0, p0, vip0, backing_for_slot(0));
        register_in_board(&b, 1, p1, vip1, backing1);

        let st = State {
            slot: 0,
            peer_id: p0,
            virtual_ip: vip0,
            virtual_mac: redact::vlan_mac(&p0.0),
            backing_ip: backing_for_slot(0),
            loopback_base: 0,
            loopback_span: 16,
            hostname_lower: String::new(),
            synthetic_hostname: None,
            real_ifaces: OnceLock::new(),
            board: Some(b),
            snap: Mutex::new((Instant::now() - Duration::from_secs(10), Vec::new())),
        };

        let sock = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
        let raw = sock.as_raw_socket() as usize;
        let mut to = [0u8; 16];
        to[0..2].copy_from_slice(&AF_INET.to_le_bytes());
        to[2..4].copy_from_slice(&51234u16.to_be_bytes());
        to[4..8].copy_from_slice(&vip1.octets());

        // Unmarked or negatively cached sockets sending to a local split-screen peer's
        // 10.240/12 IP get rewritten to that slot's backing IP (game-to-game shortcut).
        assert_eq!(own_socket_cached(raw), None);
        note_socket_owner(raw, false);
        assert_eq!(own_socket_cached(raw), Some(false));
        assert!(!is_own_socket(raw));
        match unsafe { plan_udp_send_in(&st, raw, to.as_ptr(), to.len() as i32) } {
            UdpSendAction::Rewrite(buf) => {
                assert_eq!(unsafe { parse_sa(buf.as_ptr(), 16) }, Some((SocketAddrV4::new(backing1, 51234), false)));
            }
            _ => panic!("expected unmarked socket to rewrite to local slot backing IP"),
        }

        // Once marked as PeerParty's own socket (e.g. a cloned Photon host sender),
        // vlan must pass so ipfwd can route the reply back through the forwarder.
        note_own_socket(raw);
        assert_eq!(own_socket_cached(raw), Some(true));
        assert!(is_own_socket(raw));
        assert!(matches!(unsafe { plan_udp_send_in(&st, raw, to.as_ptr(), to.len() as i32) }, UdpSendAction::Pass));

        clear_own_socket(raw);
        let b = st.board.as_ref().unwrap();
        unregister_from_board(b, 0);
        unregister_from_board(b, 1);
    }

    #[test]
    fn game_caller_guard_marks_hook_wrappers_as_game_while_bypass_wins() {
        assert!(!game_caller());
        {
            let _g = GameCallerGuard::enter();
            assert!(game_caller());
            assert!(!caller_is_peerparty());
            {
                let _b = BypassGuard::enter();
                assert!(caller_is_peerparty(), "internal BypassGuard must override GameCallerGuard");
            }
            assert!(!caller_is_peerparty());
        }
        assert!(!game_caller());
    }
}
