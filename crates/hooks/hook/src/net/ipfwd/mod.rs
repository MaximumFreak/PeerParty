//! Games where a player types the host's IP address: their socket calls to a peer's
//! stand-in address (10.240.x.y by default, or 198.18.x.y on overlap fallback, shown
//! in the overlay's Internet page) are redirected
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
//! GetOverlappedResult(Ex) (overlapped.rs detours, shared), a thread-pool IO object's
//! callback (CreateThreadpoolIo) or BindIoCompletionCallback's. The last two are wrapped
//! for socket and pipe handles only (GetFileType says "pipe" for both).
//! `PEERPARTY_SKIP=ipfwd` turns it off.

pub(super) mod addr;
mod ext;
mod hooks;
mod pending;
mod state;
mod wait;
mod ws2;

#[cfg(test)]
mod tests;

use peerparty_core::Event;
use peerparty_core::fwd::{self, Forwarder};

use crate::log;
use crate::sys::detour::DetourSlot;
use crate::sys::pe::Export;
use crate::sys::win::proc_addr;

use self::hooks::{
    Accept, BindIo, CloseSocket, Connect, CreateTpIo, GetPeerName, GetQueued, GetQueuedEx, HOOKS,
    RecvFrom, SendTo, WaitMany, WaitManyEx, WaitOne, WaitOneEx, WsaAccept, WsaConnect,
    WsaGetResult, WsaIoctl, WsaRecvFrom, WsaSendTo, WsaWaitEvents,
};
use self::state::STATE;

pub use self::pending::overlapped_result;

/// Whether PeerParty itself has hooked Winsock's connect (net.rs tells its own patch from
/// another module's).
pub fn hooks_connect() -> bool {
    HOOKS.connect.is_armed()
}

/// The first 14 bytes of Winsock's `connect` right after PeerParty armed its detour.
pub fn connect_prologue() -> Option<[u8; 14]> {
    HOOKS.connect.inner_prologue()
}

/// Whether Winsock's `connect` was cooperatively re-wrapped over a third-party patch.
pub fn connect_rewrapped() -> bool {
    HOOKS.connect.is_outer_armed()
}

/// Re-wraps `connect` / `WSAConnect` if a later module overwrote PeerParty's prologues.
pub fn rewrap_patched() -> usize {
    let mut n = 0;
    n += usize::from(HOOKS.connect.rewrap_if_overwritten(
        ws2::detour_connect_outer,
        "ipfwd",
        "connect",
    ));
    n += usize::from(HOOKS.wsaconnect.rewrap_if_overwritten(
        ws2::detour_wsaconnect_outer,
        "ipfwd",
        "WSAConnect",
    ));
    n
}

/// Whether the forwarder runs (internet play is on and winsock is hooked): typed-IP
/// addresses (stand-ins) then reach internet peers.
pub fn active() -> bool {
    STATE.fwd().is_some()
}

/// Returns the hooked process's currently open listening game ports as `(tcp, port)`
/// pairs (empty if the forwarder is not active).
pub fn listening_ports() -> Vec<(bool, u16)> {
    STATE.fwd().map_or_else(Vec::new, |f| f.listening_ports())
}

/// Whether `10.240.0.0/12` is actively used for internet stand-in or virtual LAN
/// addresses (queries the live `Forwarder` when started, otherwise probes local adapters).
pub(crate) fn routes_vlan_ip() -> bool {
    STATE
        .fwd()
        .map_or_else(fwd::default_rfc1918_stand_in, |f| f.routes_vlan_ip())
}

/// The internet peer behind a client a server in this process sees at `addr`: a
/// stand-in (a rewritten datagram sender), one of our UDP aliases, or the loopback end
/// of a stream we opened to the game.
pub fn forwarded_peer(addr: std::net::SocketAddr) -> Option<peerparty_core::PeerId> {
    let f = STATE.fwd()?;
    let mapped = match addr.ip() {
        std::net::IpAddr::V4(v4) => Some(v4),
        std::net::IpAddr::V6(v6) => v6.to_ipv4_mapped(),
    };
    if let Some(v4) = mapped
        && f.is_routable_ip(v4)
    {
        return f.peer_at(v4);
    }
    f.forwarded_peer(addr)
}

/// Whether internet play is configured (a room code or public sessions): only then do
/// typed-IP games need the forwarder (on a LAN they reach each other's real addresses).
pub(crate) fn internet_configured() -> bool {
    let c = crate::config::HookConfig::global();
    c.net.room.is_some() || c.net.public == Some(true)
}

pub(crate) fn note_local_port(s: usize, port: u16) {
    STATE.note_local_port(s, port);
}

pub(crate) fn forget_local_port(s: usize) {
    STATE.forget_local_port(s);
}

pub(crate) fn forget_pending_socket(s: usize) {
    pending::PENDING.forget_socket(s);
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
        HOOKS.connect.arm(
            // SAFETY: `a` is the `connect` export from `ws2_32.dll`.
            unsafe { std::mem::transmute::<*const (), Connect>(a) },
            ws2::detour_connect,
            "ipfwd",
            "connect",
        )
    });
    n += hook_one(exports, "WSAConnect", |a| {
        HOOKS.wsaconnect.arm(
            // SAFETY: `a` is the `WSAConnect` export from `ws2_32.dll`.
            unsafe { std::mem::transmute::<*const (), WsaConnect>(a) },
            ws2::detour_wsaconnect,
            "ipfwd",
            "WSAConnect",
        )
    });
    n += hook_one(exports, "sendto", |a| {
        arm(
            &HOOKS.sendto,
            // SAFETY: `a` is the `sendto` export from `ws2_32.dll`.
            unsafe { std::mem::transmute::<*const (), SendTo>(a) },
            ws2::detour_sendto,
            "sendto",
        )
    });
    n += hook_one(exports, "WSASendTo", |a| {
        arm(
            &HOOKS.wsasendto,
            // SAFETY: `a` is the `WSASendTo` export from `ws2_32.dll`.
            unsafe { std::mem::transmute::<*const (), WsaSendTo>(a) },
            ws2::detour_wsasendto,
            "WSASendTo",
        )
    });
    n += hook_one(exports, "recvfrom", |a| {
        arm(
            &HOOKS.recvfrom,
            // SAFETY: `a` is the `recvfrom` export from `ws2_32.dll`.
            unsafe { std::mem::transmute::<*const (), RecvFrom>(a) },
            ws2::detour_recvfrom,
            "recvfrom",
        )
    });
    n += hook_one(exports, "WSARecvFrom", |a| {
        arm(
            &HOOKS.wsarecvfrom,
            // SAFETY: `a` is the `WSARecvFrom` export from `ws2_32.dll`.
            unsafe { std::mem::transmute::<*const (), WsaRecvFrom>(a) },
            ws2::detour_wsarecvfrom,
            "WSARecvFrom",
        )
    });
    n += hook_one(exports, "accept", |a| {
        arm(
            &HOOKS.accept,
            // SAFETY: `a` is the `accept` export from `ws2_32.dll`.
            unsafe { std::mem::transmute::<*const (), Accept>(a) },
            ws2::detour_accept,
            "accept",
        )
    });
    n += hook_one(exports, "WSAAccept", |a| {
        arm(
            &HOOKS.wsaaccept,
            // SAFETY: `a` is the `WSAAccept` export from `ws2_32.dll`.
            unsafe { std::mem::transmute::<*const (), WsaAccept>(a) },
            ws2::detour_wsaaccept,
            "WSAAccept",
        )
    });
    n += hook_one(exports, "getpeername", |a| {
        arm(
            &HOOKS.getpeername,
            // SAFETY: `a` is the `getpeername` export from `ws2_32.dll`.
            unsafe { std::mem::transmute::<*const (), GetPeerName>(a) },
            ws2::detour_getpeername,
            "getpeername",
        )
    });
    n += hook_one(exports, "WSAIoctl", |a| {
        arm(
            &HOOKS.wsaioctl,
            // SAFETY: `a` is the `WSAIoctl` export from `ws2_32.dll`.
            unsafe { std::mem::transmute::<*const (), WsaIoctl>(a) },
            ext::detour_wsaioctl,
            "WSAIoctl",
        )
    });
    n += hook_one(exports, "WSAGetOverlappedResult", |a| {
        arm(
            &HOOKS.wsagetresult,
            // SAFETY: `a` is the `WSAGetOverlappedResult` export from `ws2_32.dll`.
            unsafe { std::mem::transmute::<*const (), WsaGetResult>(a) },
            pending::detour_wsagetresult,
            "WSAGetOverlappedResult",
        )
    });
    if !vlan_on {
        n += hook_one(exports, "closesocket", |a| {
            arm(
                &HOOKS.closesocket,
                // SAFETY: `a` is the `closesocket` export from `ws2_32.dll`.
                unsafe { std::mem::transmute::<*const (), CloseSocket>(a) },
                ws2::detour_closesocket,
                "closesocket",
            )
        });
    }
    n += hook_completion_and_waits(exports);
    // GetOverlappedResult(Ex): shared dispatcher in `overlapped` notifies both ipfwd and input::hid.
    if let Some(hooks) = HOST_HOOKS.get() {
        n += (hooks.install_overlapped)();
    }
    if n > 0 && ipfwd_on {
        spawn_forwarder();
    }
    n
}

fn hook_completion_and_waits(exports: &[Export]) -> usize {
    let mut n = 0;
    // IO completion ports and thread-pool IO live in kernelbase (kernel32's call there).
    if let Some(kb) = module("kernelbase.dll") {
        if let Some(a) = proc_addr(kb, c"GetQueuedCompletionStatus") {
            n += usize::from(arm(
                &HOOKS.getqueued,
                // SAFETY: `a` is `GetQueuedCompletionStatus` from `kernelbase.dll`.
                unsafe { std::mem::transmute::<usize, GetQueued>(a) },
                pending::detour_getqueued,
                "GetQueuedCompletionStatus",
            ));
        }
        if let Some(a) = proc_addr(kb, c"GetQueuedCompletionStatusEx") {
            n += usize::from(arm(
                &HOOKS.getqueued_ex,
                // SAFETY: `a` is `GetQueuedCompletionStatusEx` from `kernelbase.dll`.
                unsafe { std::mem::transmute::<usize, GetQueuedEx>(a) },
                pending::detour_getqueued_ex,
                "GetQueuedCompletionStatusEx",
            ));
        }
        if let Some(a) = proc_addr(kb, c"CreateThreadpoolIo") {
            n += usize::from(arm(
                &HOOKS.create_tp_io,
                // SAFETY: `a` is `CreateThreadpoolIo` from `kernelbase.dll`.
                unsafe { std::mem::transmute::<usize, CreateTpIo>(a) },
                pending::detour_create_tp_io,
                "CreateThreadpoolIo",
            ));
        }
        // Waits on an OVERLAPPED's event, after which a game reads the result itself.
        if let Some(a) = proc_addr(kb, c"WaitForSingleObject") {
            n += usize::from(arm(
                &HOOKS.wait_one,
                // SAFETY: `a` is `WaitForSingleObject` from `kernelbase.dll`.
                unsafe { std::mem::transmute::<usize, WaitOne>(a) },
                wait::detour_wait_one,
                "WaitForSingleObject",
            ));
        }
        if let Some(a) = proc_addr(kb, c"WaitForSingleObjectEx") {
            n += usize::from(arm(
                &HOOKS.wait_one_ex,
                // SAFETY: `a` is `WaitForSingleObjectEx` from `kernelbase.dll`.
                unsafe { std::mem::transmute::<usize, WaitOneEx>(a) },
                wait::detour_wait_one_ex,
                "WaitForSingleObjectEx",
            ));
        }
        if let Some(a) = proc_addr(kb, c"WaitForMultipleObjects") {
            n += usize::from(arm(
                &HOOKS.wait_many,
                // SAFETY: `a` is `WaitForMultipleObjects` from `kernelbase.dll`.
                unsafe { std::mem::transmute::<usize, WaitMany>(a) },
                wait::detour_wait_many,
                "WaitForMultipleObjects",
            ));
        }
        if let Some(a) = proc_addr(kb, c"WaitForMultipleObjectsEx") {
            n += usize::from(arm(
                &HOOKS.wait_many_ex,
                // SAFETY: `a` is `WaitForMultipleObjectsEx` from `kernelbase.dll`.
                unsafe { std::mem::transmute::<usize, WaitManyEx>(a) },
                wait::detour_wait_many_ex,
                "WaitForMultipleObjectsEx",
            ));
        }
    }
    n += hook_one(exports, "WSAWaitForMultipleEvents", |a| {
        arm(
            &HOOKS.wsa_wait,
            // SAFETY: `a` is the `WSAWaitForMultipleEvents` export from `ws2_32.dll`.
            unsafe { std::mem::transmute::<*const (), WsaWaitEvents>(a) },
            wait::detour_wsa_wait,
            "WSAWaitForMultipleEvents",
        )
    });
    // kernel32's own code, on ntdll's thread pool.
    if let Some(k32) = module("kernel32.dll") {
        if let Some(a) = proc_addr(k32, c"BindIoCompletionCallback") {
            n += usize::from(arm(
                &HOOKS.bind_io,
                // SAFETY: `a` is `BindIoCompletionCallback` from `kernel32.dll`.
                unsafe { std::mem::transmute::<usize, BindIo>(a) },
                pending::detour_bind_io,
                "BindIoCompletionCallback",
            ));
        }
        let kb = module("kernelbase.dll").and_then(|kb| proc_addr(kb, c"CreateThreadpoolIo"));
        // SAFETY: `a` is the resolved `CreateThreadpoolIo` export address in `kernel32.dll`.
        if let Some(a) = proc_addr(k32, c"CreateThreadpoolIo").map(|a| unsafe { past_jump(a) })
            && Some(a) != kb
        {
            n += usize::from(arm(
                &HOOKS.create_tp_io_k32,
                // SAFETY: `a` is the resolved `CreateThreadpoolIo` target in `kernel32.dll`.
                unsafe { std::mem::transmute::<usize, CreateTpIo>(a) },
                pending::detour_create_tp_io_k32,
                "kernel32 CreateThreadpoolIo",
            ));
        }
    }
    n
}

fn spawn_forwarder() {
    STATE.set_starting(true);
    if std::thread::Builder::new()
        .name("peerparty-ipfwd-start".into())
        .spawn(|| {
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
                STATE.set_starting(false);
                return;
            };
            let f = Forwarder::new(lan.clone(), Some(crate::net::pump), core_log);
            if crate::net::vlan::active() {
                crate::net::vlan::sync_forwarder(&f);
            }
            f.ensure_pump();
            let range = if f.routes_vlan_ip() {
                "10.240.x.y"
            } else {
                "198.18.x.y"
            };
            if STATE.set_fwd(f).is_ok() {
                log!("ipfwd: on; games that ask for an IP reach internet players at their {range} address (overlay: Internet), and other PCs' Photon servers are reached over PeerParty");
            }
            STATE.set_starting(false);
        })
        .is_err()
    {
        STATE.set_starting(false);
    }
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
pub(crate) struct IpfwdHostHooks {
    pub install_overlapped: fn() -> usize,
    pub ipc_handed_over: fn() -> bool,
}

static HOST_HOOKS: std::sync::OnceLock<IpfwdHostHooks> = std::sync::OnceLock::new();

pub(crate) fn register_host_hooks(hooks: IpfwdHostHooks) {
    if HOST_HOOKS.set(hooks).is_err() {
        crate::log!(
            "warning: net::ipfwd::register_host_hooks called more than once; ignoring duplicate"
        );
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LanGate {
    Wait,
    Abort,
    Start,
}

pub(super) fn lan_gate(
    handed_over_exclusively: bool,
    sdk_seen: bool,
    starter_pending: bool,
    waited: std::time::Duration,
) -> LanGate {
    if handed_over_exclusively {
        return LanGate::Abort;
    }
    if sdk_seen || (waited >= STARTER_WAIT && !starter_pending) || waited >= STARTER_WAIT_MAX {
        return LanGate::Start;
    }
    LanGate::Wait
}

fn lan_once_the_game() -> Option<&'static peerparty_core::Lan> {
    let since = std::time::Instant::now();
    loop {
        if let Some(l) = crate::net::lan_if_started() {
            return Some(l);
        }
        let handed_over = HOST_HOOKS.get().is_some_and(|h| (h.ipc_handed_over)());
        match lan_gate(
            handed_over,
            crate::child::sdk_seen(),
            crate::child::starter_pending(),
            since.elapsed(),
        ) {
            LanGate::Abort => {
                log!("ipfwd: a program this one started is the game; no LAN in this one");
                return None;
            }
            LanGate::Start => return crate::net::lan(),
            LanGate::Wait => std::thread::sleep(std::time::Duration::from_millis(100)),
        }
    }
}

fn core_log(line: &str) {
    log!("{line}");
}

/// An engine event (net.rs hands every one over): channel events for the forwarder,
/// and the address to type for a player who arrives over the internet.
pub fn event(ev: &Event) {
    let Some(f) = STATE.fwd() else { return };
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
            f.display_address_of(*peer)
        );
    }
}

fn module(name: &str) -> Option<windows_sys::Win32::Foundation::HMODULE> {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    let wide = crate::sys::win::wide(name);
    // SAFETY: `wide` is a NUL-terminated UTF-16 module name valid for the call.
    let m = unsafe { GetModuleHandleW(wide.as_ptr()) };
    (!m.is_null()).then_some(m)
}

/// Where a function that starts with a `jmp rel32` (kernel32's exports that lead to
/// their code elsewhere in kernel32) really starts; else `a`.
///
/// # Safety
/// `a` must point to readable executable code of a function (at least 5 bytes if it starts with `0xE9`).
unsafe fn past_jump(a: usize) -> usize {
    let p = a as *const u8;
    // SAFETY: Caller guarantees `a` points to readable function code.
    if unsafe { *p } == 0xE9 {
        // SAFETY: Caller guarantees at least 5 readable bytes when the opcode is `jmp rel32`.
        let rel = unsafe { std::ptr::read_unaligned(p.add(1).cast::<i32>()) };
        return (a as isize + 5 + rel as isize) as usize;
    }
    a
}

fn hook_one(exports: &[Export], name: &str, install: impl FnOnce(*const ()) -> bool) -> usize {
    crate::sys::detour::hook_one(exports, "ipfwd", name, install)
}

fn arm<T>(slot: &DetourSlot<T>, target: T, detour: T, label: &str) -> bool
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    slot.arm(target, detour, "ipfwd", label)
}
