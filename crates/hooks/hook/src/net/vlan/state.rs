//! Shared runtime state, constants, types, and hook slots for virtual LAN isolation.

pub(super) use peerparty_core::sync::{RwLock, traced};
use std::cell::Cell;
pub(super) use std::collections::{HashMap, HashSet, VecDeque};
pub(super) use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
pub(super) use std::os::windows::io::AsRawSocket;
pub(super) use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
pub(super) use std::sync::{Arc, LazyLock, OnceLock};
pub(super) use std::time::{Duration, Instant};

pub(super) use peerparty_core::PeerId;
pub(super) use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
pub(super) use windows_sys::Win32::NetworkManagement::IpHelper::{
    IF_TYPE_SOFTWARE_LOOPBACK, IP_ADAPTER_ADDRESSES_LH, IP_ADAPTER_INFO, MIB_IPADDRTABLE,
};
pub(super) use windows_sys::Win32::Networking::WinSock::{
    AF_INET, AF_INET6, IN_ADDR, IP_ADD_MEMBERSHIP, IP_DROP_MEMBERSHIP, IP_MULTICAST_IF,
    IP_MULTICAST_LOOP, IPPROTO_IP, IPPROTO_IPV6, IPV6_V6ONLY, SO_BROADCAST, SO_RCVBUF, SOCKADDR,
    SOCKADDR_IN, SOL_SOCKET, WSAIoctl, WSASetLastError, getsockname, getsockopt, setsockopt,
};
pub(super) use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
pub(super) use windows_sys::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleFileNameW, GetModuleHandleExW,
};
use windows_sys::Win32::System::Memory::UnmapViewOfFile;

pub(super) use crate::log;
use crate::sys::detour::DetourSlot;
pub(super) use crate::sys::pe::Export;

pub const FANOUT_INLINE_CAP: usize = 8;

/// Stack-buffered target list for broadcast/multicast fan-out so typical <=8-player LAN
/// sessions allocate zero heap memory per packet.
pub enum FanOutTargets {
    Stack([SocketAddrV4; FANOUT_INLINE_CAP], usize),
    Heap(Vec<SocketAddrV4>),
}

impl FanOutTargets {
    pub(super) fn new() -> Self {
        Self::Stack(
            [SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0); FANOUT_INLINE_CAP],
            0,
        )
    }

    pub(super) fn push(&mut self, addr: SocketAddrV4) {
        match self {
            Self::Stack(arr, len) => {
                if let Some(slot) = arr.get_mut(*len) {
                    *slot = addr;
                    *len += 1;
                } else {
                    let mut v = Vec::with_capacity(FANOUT_INLINE_CAP + 1);
                    v.extend_from_slice(arr.get(..*len).unwrap_or(arr));
                    v.push(addr);
                    *self = Self::Heap(v);
                }
            }
            Self::Heap(v) => v.push(addr),
        }
    }

    pub fn as_slice(&self) -> &[SocketAddrV4] {
        match self {
            Self::Stack(arr, len) => arr.get(..*len).unwrap_or_default(),
            Self::Heap(v) => v.as_slice(),
        }
    }

    pub fn len(&self) -> usize {
        match self {
            Self::Stack(_, len) => *len,
            Self::Heap(v) => v.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn iter(&self) -> core::slice::Iter<'_, SocketAddrV4> {
        self.as_slice().iter()
    }
}

pub const MAX_SLOTS: usize = 16;
pub(super) const MAX_SLOT_PIDS: usize = 4;
pub(super) const MAX_PORTS: usize = 64;
pub(super) const MAX_MCAST: usize = 16;
pub(super) const BOARD_MAGIC: u32 = 0x5050_564C; // "PPVL"
pub(super) const BOARD_VERSION: u32 = 1;
pub(super) const VLAN_MASK: Ipv4Addr = Ipv4Addr::new(255, 240, 0, 0);
pub(super) const VLAN_GATEWAY: Ipv4Addr = Ipv4Addr::new(10, 240, 0, 1);
pub(super) const VLAN_BROADCAST: Ipv4Addr = Ipv4Addr::new(10, 255, 255, 255);
pub(super) const SIO_GET_INTERFACE_LIST: u32 = 0x4004_747F;
pub(super) const SIO_UDP_CONNRESET: u32 = 0x9800_000C;
pub(super) const IFF_UP: u32 = 0x0000_0001;
pub(super) const IFF_LOOPBACK: u32 = 0x0000_0004;
pub(super) const IF_OPER_STATUS_UP: i32 = 1;
pub(super) const IF_OPER_STATUS_DOWN: i32 = 2;
pub(super) const MAX_DNS_CACHE: usize = 512;
pub(super) const MAX_NATIVE_LOOPBACK_PORTS: usize = 256;
pub(super) const MAX_ALIASED_PEERS_PER_SOCK: usize = 64;

type NativeLoopbackPortCache = (HashSet<(bool, u16)>, VecDeque<(bool, u16)>);
pub(super) const MAX_EXT_ALIASES_PER_SOCK: usize = 512;
pub(super) const HARD_MAX_EXT_ALIASES_PER_SOCK: usize = 1024;
pub(super) const MAX_CONNECTED_EXT_ALIASES_PER_SOCK: usize = 32;
pub(super) const EXT_ALIAS_REUSE_IDLE: Duration = Duration::from_secs(1);
pub(super) const EXT_UDP_RCVBUF_BYTES: i32 = 512 * 1024;
pub(super) const SNAPSHOT_TTL: Duration = Duration::from_millis(50);
pub(super) const SNAPSHOT_PRUNE_TTL: Duration = Duration::from_millis(2000);
pub(super) const MAX_UDP_ROUTE_LOGS: usize = 64;

// --- Shared-memory virtual LAN board (identical layout on x86 and x64) ----------------

#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct McastEntry {
    pub(super) group: [u8; 4],
    pub(super) port: u16,
    pub(super) _pad: u16,
}

impl McastEntry {
    pub(super) const EMPTY: Self = Self {
        group: [0; 4],
        port: 0,
        _pad: 0,
    };
}

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct SlotEntry {
    pub(super) pids: [u32; MAX_SLOT_PIDS],
    pub(super) peer_id: [u8; 16],
    pub(super) virtual_ip: [u8; 4],
    pub(super) backing_ip: [u8; 4],
    pub(super) udp_ports: [u16; MAX_PORTS],
    pub(super) tcp_ports: [u16; MAX_PORTS],
    pub(super) loopback_udp_ports: [u16; MAX_PORTS],
    pub(super) loopback_tcp_ports: [u16; MAX_PORTS],
    pub(super) mcast: [McastEntry; MAX_MCAST],
}

impl SlotEntry {
    pub(super) const EMPTY: Self = Self {
        pids: [0; MAX_SLOT_PIDS],
        peer_id: [0; 16],
        virtual_ip: [0; 4],
        backing_ip: [0; 4],
        udp_ports: [0; MAX_PORTS],
        tcp_ports: [0; MAX_PORTS],
        loopback_udp_ports: [0; MAX_PORTS],
        loopback_tcp_ports: [0; MAX_PORTS],
        mcast: [McastEntry::EMPTY; MAX_MCAST],
    };
}

#[repr(C)]
pub(super) struct VlanBoardShm {
    pub(super) magic: u32,
    pub(super) version: u32,
    pub(super) slots: [SlotEntry; MAX_SLOTS],
}

pub(super) struct BoardMapping {
    pub(super) _mapping: HANDLE,
    pub(super) mutex: HANDLE,
    pub(super) ptr: *mut VlanBoardShm,
}

// SAFETY: Access to `ptr` is always serialized through the named Windows mutex `mutex`.
unsafe impl Send for BoardMapping {}
// SAFETY: Access to `ptr` is always serialized through the named Windows mutex `mutex`.
unsafe impl Sync for BoardMapping {}

impl Drop for BoardMapping {
    fn drop(&mut self) {
        // SAFETY: Each pointer/handle is owned solely by this `BoardMapping` and cleaned up once on drop.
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
pub(super) struct SlotSnap {
    pub(super) slot: usize,
    pub(super) peer_id: PeerId,
    pub(super) virtual_ip: Ipv4Addr,
    pub(super) backing_ip: Ipv4Addr,
    pub(super) udp_ports: Vec<u16>,
    pub(super) tcp_ports: Vec<u16>,
    pub(super) loopback_udp_ports: Vec<u16>,
    pub(super) loopback_tcp_ports: Vec<u16>,
    pub(super) mcast: Vec<(Ipv4Addr, u16)>,
}

pub(super) struct SnapCache {
    pub(super) updated_at: Option<Instant>,
    pub(super) pruned_at: Option<Instant>,
    pub(super) raw_slots: [SlotEntry; MAX_SLOTS],
    pub(super) has_raw: bool,
    pub(super) slots: Vec<SlotSnap>,
}

impl SnapCache {
    pub(super) const fn new() -> Self {
        Self {
            updated_at: None,
            pruned_at: None,
            raw_slots: [SlotEntry::EMPTY; MAX_SLOTS],
            has_raw: false,
            slots: Vec::new(),
        }
    }
}

pub(super) struct State {
    pub(super) slot: u32,
    pub(super) peer_id: PeerId,
    pub(super) virtual_ip: Ipv4Addr,
    pub(super) virtual_mac: [u8; 6],
    pub(super) backing_ip: Ipv4Addr,
    pub(super) loopback_base: u8,
    pub(super) loopback_span: u8,
    pub(super) hostname_lower: String,
    pub(super) synthetic_hostname: Option<String>,
    pub(super) real_ifaces: OnceLock<(Vec<Ipv4Addr>, Vec<Ipv4Addr>)>,
    pub(super) board: Option<BoardMapping>,
    pub(super) snap: traced::Mutex<SnapCache>,
}

// --- Per-socket tracking & companion external UDP state -------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SockKind {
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
    /// Socket bound natively to ephemeral `127.0.0.1:0` (not isolated or on the board).
    NativeLoopback { is_udp: bool, port: u16 },
}

pub(super) struct ExtAlias {
    pub(super) sock: Arc<UdpSocket>,
    pub(super) local: SocketAddrV4,
    pub(super) _own: peerparty_core::own::Held,
    pub(super) last_used: Instant,
    pub(super) connected: bool,
}

pub struct ExtUdp {
    pub(super) slot: u32,
    pub(super) sock: UdpSocket,
    pub(super) dead: Arc<AtomicBool>,
    pub(super) aliases: Arc<traced::Mutex<HashMap<SocketAddrV4, ExtAlias>>>,
    pub(super) by_local: Arc<traced::Mutex<HashMap<SocketAddrV4, SocketAddrV4>>>,
}

impl ExtUdp {
    pub fn send_to(&self, data: &[u8], dest: SocketAddrV4) -> std::io::Result<usize> {
        let _bypass = BypassGuard::enter();
        self.sock.send_to(data, dest)
    }
}

// --- Hook slots -----------------------------------------------------------------------

pub(super) type Bind = unsafe extern "system" fn(usize, *const u8, i32) -> i32;
pub(super) type Listen = unsafe extern "system" fn(usize, i32) -> i32;
pub(super) type GetSockName = unsafe extern "system" fn(usize, *mut u8, *mut i32) -> i32;
pub(super) type SetSockOpt = unsafe extern "system" fn(usize, i32, i32, *const u8, i32) -> i32;
pub(super) type CloseSocket = unsafe extern "system" fn(usize) -> i32;
pub(super) type GetHostName = unsafe extern "system" fn(*mut u8, i32) -> i32;
pub(super) type GetHostNameW = unsafe extern "system" fn(*mut u16, i32) -> i32;
pub(super) type GetAdaptersAddressesFn = unsafe extern "system" fn(
    u32,
    u32,
    *mut core::ffi::c_void,
    *mut IP_ADAPTER_ADDRESSES_LH,
    *mut u32,
) -> u32;
pub(super) type GetAdaptersInfoFn =
    unsafe extern "system" fn(*mut IP_ADAPTER_INFO, *mut u32) -> u32;
pub(super) type GetIpAddrTableFn =
    unsafe extern "system" fn(*mut MIB_IPADDRTABLE, *mut u32, i32) -> u32;

/// All armed Winsock and `iphlpapi` detours for virtual LAN isolation.
///
/// Every slot is write-once (`DetourSlot`) at hook installation and lock-free on hot-path reads.
pub(super) struct VlanHooks {
    pub(super) bind: DetourSlot<Bind>,
    pub(super) listen: DetourSlot<Listen>,
    pub(super) getsockname: DetourSlot<GetSockName>,
    pub(super) setsockopt: DetourSlot<SetSockOpt>,
    pub(super) closesocket: DetourSlot<CloseSocket>,
    pub(super) gethostname: DetourSlot<GetHostName>,
    pub(super) gethostnamew: DetourSlot<GetHostNameW>,
    pub(super) get_adapters_addresses: DetourSlot<GetAdaptersAddressesFn>,
    pub(super) get_adapters_info: DetourSlot<GetAdaptersInfoFn>,
    pub(super) get_ip_addr_table: DetourSlot<GetIpAddrTableFn>,
}

impl VlanHooks {
    pub(super) const fn new() -> Self {
        Self {
            bind: DetourSlot::new(),
            listen: DetourSlot::new(),
            getsockname: DetourSlot::new(),
            setsockopt: DetourSlot::new(),
            closesocket: DetourSlot::new(),
            gethostname: DetourSlot::new(),
            gethostnamew: DetourSlot::new(),
            get_adapters_addresses: DetourSlot::new(),
            get_adapters_info: DetourSlot::new(),
            get_ip_addr_table: DetourSlot::new(),
        }
    }
}

pub(super) static HOOKS: VlanHooks = VlanHooks::new();

// --- Process-global runtime state -----------------------------------------------------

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
/// - `lan_wanted`, `last_fwd_sync_ms`, `aliased_any`, `ext_by_local_count`,
///   `udp_route_logged_count`, and `inbound_logged` are lock-free atomics;
///   `state`, `overlapped_sink`, `hook_range`, and `start_time` are write-once `OnceLock`s.
pub(super) struct VlanRuntime {
    pub(super) state: OnceLock<Option<State>>,
    /// Set once the game binds a virtual LAN port or sends a broadcast while PeerParty
    /// networking is on, waking `ipfwd`'s starter thread for non-SDK native-LAN games.
    pub(super) lan_wanted: AtomicBool,
    pub(super) last_fwd_sync_ms: AtomicU64,
    pub(super) sockets: LazyLock<RwLock<HashMap<usize, SockKind>>>,
    /// Bounded cache of `(is_udp, port)` pairs assigned by native `bind(127.0.0.1:0)` calls
    /// in this process so subsequent in-process binds reusing that ephemeral port stay native
    /// instead of splitting a loopback socketpair across `127.0.0.1` and the slot namespace.
    pub(super) native_loopback_ports: LazyLock<RwLock<NativeLoopbackPortCache>>,
    /// Refcounted live `(is_udp, port)` pairs currently tracked as `SockKind::NativeLoopback`
    /// in `sockets` so `has_native_loopback` is O(1) without scanning all open sockets.
    pub(super) native_loopback_live: LazyLock<RwLock<HashMap<(bool, u16), usize>>>,
    /// Lock-free count of `native_loopback_live` entries so hot-path checks skip locking when empty.
    pub(super) native_loopback_live_count: AtomicUsize,
    /// Per-socket peer-address aliases kept separately from `sockets` so dialing a local slot
    /// via `127.0.0.1` or the PC's real LAN IP never overwrites a socket's `VlanBound` state.
    pub(super) aliased_peers: LazyLock<RwLock<HashMap<usize, HashMap<SocketAddrV4, Ipv4Addr>>>>,
    /// Fast lock-free guard for `aliased_peers` so inbound packets skip the lock when empty.
    pub(super) aliased_any: AtomicBool,
    /// Cached socket ownership (`true` = PeerParty's own socket, never rewritten by `vlan` on
    /// send or receive; `false` = game socket, avoiding repeated stack walks on unbound sends).
    pub(super) own_sockets: LazyLock<RwLock<HashMap<usize, bool>>>,
    pub(super) ext_udp: LazyLock<traced::Mutex<HashMap<usize, Arc<ExtUdp>>>>,
    pub(super) ext_by_local: LazyLock<traced::Mutex<HashMap<SocketAddrV4, SocketAddrV4>>>,
    /// Lock-free count of `ext_by_local` entries so inbound packets skip locking when empty.
    pub(super) ext_by_local_count: AtomicUsize,
    pub(super) overlapped_sink: OnceLock<Option<SocketAddrV4>>,
    pub(super) dns_ips: LazyLock<traced::Mutex<(HashSet<Ipv4Addr>, VecDeque<Ipv4Addr>)>>,
    pub(super) hook_range: OnceLock<(usize, usize)>,
    pub(super) module_net_cache: LazyLock<traced::Mutex<Vec<(usize, bool)>>>,
    pub(super) start_time: OnceLock<Instant>,
    /// Bounded set of `(route_kind, target_slot, dst_port)` pairs already logged for local
    /// UDP routing diagnostics so split-screen traffic is visible without spamming logs.
    pub(super) udp_route_logged: LazyLock<traced::Mutex<HashSet<(u8, usize, u16)>>>,
    pub(super) udp_route_logged_count: AtomicUsize,
    /// Bitmask of peer slots (`0..MAX_SLOTS`) whose first inbound rewrite has been logged.
    pub(super) inbound_logged: AtomicU32,
}

impl VlanRuntime {
    const fn new() -> Self {
        Self {
            state: OnceLock::new(),
            lan_wanted: AtomicBool::new(false),
            last_fwd_sync_ms: AtomicU64::new(0),
            sockets: LazyLock::new(RwLock::default),
            native_loopback_ports: LazyLock::new(RwLock::default),
            native_loopback_live: LazyLock::new(RwLock::default),
            native_loopback_live_count: AtomicUsize::new(0),
            aliased_peers: LazyLock::new(RwLock::default),
            aliased_any: AtomicBool::new(false),
            own_sockets: LazyLock::new(RwLock::default),
            ext_udp: LazyLock::new(|| traced::Mutex::new("vlan.ext_udp", HashMap::new())),
            ext_by_local: LazyLock::new(|| traced::Mutex::new("vlan.ext_by_local", HashMap::new())),
            ext_by_local_count: AtomicUsize::new(0),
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

pub(super) static RUNTIME: VlanRuntime = VlanRuntime::new();

pub(super) fn should_log_udp_route(kind: u8, target_slot: usize, port: u16) -> bool {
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

pub(super) fn note_aliased_peer(s: usize, target_backing: SocketAddrV4, shown_ip: Ipv4Addr) {
    let mut all = RUNTIME.aliased_peers.write();
    let entry = all.entry(s).or_default();
    if entry.len() < MAX_ALIASED_PEERS_PER_SOCK || entry.contains_key(&target_backing) {
        entry.insert(target_backing, shown_ip);
        RUNTIME.aliased_any.store(true, Ordering::Release);
    }
}

pub(super) fn aliased_peer_ip(s: usize, src: SocketAddrV4) -> Option<Ipv4Addr> {
    if !RUNTIME.aliased_any.load(Ordering::Acquire) {
        return None;
    }
    RUNTIME
        .aliased_peers
        .read()
        .get(&s)
        .and_then(|m| m.get(&src).copied())
}

pub(super) fn clear_aliased_peers(s: usize) {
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
        // SAFETY: `sock` is a valid bound UDP socket and `&small` points to a 4-byte `i32`.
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
    c.process.active
        && !c.process.share_overlay
        && c.split.multi_instance
        && !crate::net::skip("vlan")
}

pub fn active() -> bool {
    RUNTIME.state.get().is_some_and(Option::is_some)
}

pub fn lan_wanted() -> bool {
    RUNTIME.lan_wanted.load(Ordering::Relaxed)
}

pub(super) fn mark_lan_wanted() {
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

pub(super) fn dns_resolved(ip: Ipv4Addr) -> bool {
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

/// Whether an explicit loopback bind should be rewritten into this slot's namespace.
/// Ephemeral `127.0.0.1:0` binds stay native because the OS assigns distinct ports across
/// processes, avoiding breakage in internal loopback socketpairs (such as async resolver
/// wakeup pipes) and preserving entries in the fixed per-slot loopback port table.
pub(crate) fn should_isolate_loopback_bind(ip: Ipv4Addr, port: u16) -> bool {
    !(ip == Ipv4Addr::LOCALHOST && port == 0)
}

pub(super) fn update_native_loopback_live(prev: Option<SockKind>, next: Option<SockKind>) {
    let dec = match prev {
        Some(SockKind::NativeLoopback { is_udp, port }) if port != 0 => Some((is_udp, port)),
        _ => None,
    };
    let inc = match next {
        Some(SockKind::NativeLoopback { is_udp, port }) if port != 0 => Some((is_udp, port)),
        _ => None,
    };
    if dec == inc {
        return;
    }
    let mut live = RUNTIME.native_loopback_live.write();
    if let Some(key) = dec
        && let std::collections::hash_map::Entry::Occupied(mut e) = live.entry(key)
    {
        let v = *e.get();
        if v <= 1 {
            e.remove();
        } else {
            *e.get_mut() = v - 1;
        }
    }
    if let Some(key) = inc {
        *live.entry(key).or_insert(0) += 1;
    }
    RUNTIME
        .native_loopback_live_count
        .store(live.len(), Ordering::Release);
}

pub(super) fn insert_socket(s: usize, kind: SockKind) -> Option<SockKind> {
    let mut m = RUNTIME.sockets.write();
    let prev = m.insert(s, kind);
    update_native_loopback_live(prev, Some(kind));
    prev
}

#[cfg(test)]
pub(super) fn remove_socket(s: usize) -> Option<SockKind> {
    let mut m = RUNTIME.sockets.write();
    let prev = m.remove(&s);
    update_native_loopback_live(prev, None);
    prev
}

/// Whether this process holds an open native ephemeral `127.0.0.1:0` bind on `(is_udp, port)`.
pub(super) fn has_native_loopback(is_udp: bool, port: u16) -> bool {
    if port == 0 || RUNTIME.native_loopback_live_count.load(Ordering::Acquire) == 0 {
        return false;
    }
    RUNTIME
        .native_loopback_live
        .read()
        .contains_key(&(is_udp, port))
}

/// Records an OS-assigned `(is_udp, port)` from a native `bind(127.0.0.1:0)` call in this
/// process so follow-up binds reusing that port remain native.
pub(super) fn note_native_loopback_port(is_udp: bool, port: u16) {
    if port == 0 {
        return;
    }
    let key = (is_udp, port);
    let mut cache = RUNTIME.native_loopback_ports.write();
    if cache.0.insert(key) {
        cache.1.push_back(key);
        while cache.1.len() > MAX_NATIVE_LOOPBACK_PORTS {
            if let Some(old) = cache.1.pop_front() {
                cache.0.remove(&old);
            }
        }
    }
}

/// Whether `(is_udp, port)` was returned by a prior native `bind(127.0.0.1:0)` in this process.
pub(super) fn is_native_loopback_port(is_udp: bool, port: u16) -> bool {
    if port == 0 {
        return false;
    }
    RUNTIME
        .native_loopback_ports
        .read()
        .0
        .contains(&(is_udp, port))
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

pub(super) fn state() -> Option<&'static State> {
    RUNTIME.state.get()?.as_ref()
}
