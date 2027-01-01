//! Photon Realtime / PUN on the LAN: PeerParty hosts Photon's name, master and game
//! servers itself, and the game's own Photon client talks to them.
//!
//! On in every game started through PeerParty. Lookups of Photon Cloud's hosts (`ns.photonengine.io`,
//! `ns.exitgames.com`, `*.exitgames.com`, `*.exitgamescloud.com`, `*.photonengine.io`,
//! `*.photonengine.cn`) resolve to one copy of PeerParty on the LAN that runs the
//! servers on Photon's usual UDP ports (5058 name server, 5055 master, 5056 game server,
//! and the 27000-27002 "alternative" ports). The first copy that needs Photon looks
//! for a peer that already hosts (LAN presence `photon=host`, lowest peer id wins);
//! if there is none after a short wait, it hosts. Every other copy's lookups resolve
//! to that peer, so all copies meet in the same rooms.
//!
//! Another PC's servers are reached at its stand-in (198.18.x): the typed-IP forwarder
//! carries Photon's UDP, TCP and WebSocket traffic over the PeerParty connection to it,
//! and the host gives such clients its own stand-in as the master and game server
//! address. So the host needs no inbound firewall permission for Photon's ports (its
//! network may be set to Public): only the PeerParty connection must exist, which either
//! side may have opened. Without the forwarder (`PEERPARTY_SKIP=ipfwd`) a LAN host is
//! given at its LAN address. A LAN host wins over an internet one.
//!
//! Ported from Luxon Server (github.com/niansa/LuxonServer, commit 147e5e5) and its
//! Luxon library (gitlab.com/luxon_project/Luxon, commit 809c9ce), both BSD-3-Clause
//! (licence in LICENSE-Luxon): ENet over UDP, GpBinary v1.6 and v1.8, payload
//! encryption (DH key exchange, or the AuthOnce secret), authentication with tokens,
//! regions, lobbies, matchmaking and rooms, properties, events and the event cache.
//! Checked against the behaviour of Photon's own .NET client (Photon3Unity3D /
//! PhotonRealtime).
//! Photon Voice rides on the same rooms (it is a Realtime client with its own app id).
//! Photon Chat is served too (chat.rs): channels, history, private messages, friends.
//! Photon Bolt rides plain Realtime rooms (its relay is event 150 to one actor), so it
//! needs nothing more. Fusion's Host / Server / Client modes get a stand-in for Photon's
//! Fusion plugin (fusion.rs), and Shared mode a server of its own (shared.rs). An
//! overview is in docs/design.md.
//!
//! `PEERPARTY_PHOTON=0` (or `PEERPARTY_SKIP=photon`) leaves Photon alone.

// The protocol modules are complete codecs and both ends of ENet: the client half,
// the plain value writers and the status getters are used by the tests only.
/// Photon Chat, served by the master server.
pub mod chat;
pub mod crypto;
pub mod enet;
#[cfg_attr(not(test), expect(dead_code, reason = "used only by unit tests"))]
pub mod fusion;
#[cfg_attr(not(test), expect(dead_code, reason = "used only by unit tests"))]
pub mod gp16;
#[cfg_attr(not(test), expect(dead_code, reason = "used only by unit tests"))]
pub mod gp18;
#[cfg_attr(not(test), expect(dead_code, reason = "used only by unit tests"))]
mod gp_common;
#[cfg_attr(not(test), expect(dead_code, reason = "used only by unit tests"))]
pub mod host;
#[cfg(test)]
mod loopback;
pub mod message;
/// Photon Quantum deterministic simulation plugin (actor 0 in a Quantum room).
pub mod quantum;
#[cfg_attr(not(test), expect(dead_code, reason = "used only by unit tests"))]
pub mod server;
/// Fusion's Shared mode server (actor 0 in a Shared room).
pub mod shared;
/// SQL lobby filters.
pub mod sql;
#[cfg(test)]
mod tests;
#[cfg_attr(not(test), expect(dead_code, reason = "used only by unit tests"))]
pub mod value;
/// Photon's WebSocket transport (host.rs serves it).
pub mod ws;
/// Photon's secure WebSockets (`wss://`), through the local HTTPS server.
pub mod wss;

use peerparty_core::sync::traced::Mutex;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, Instant};

use peerparty_core::PeerId;

use crate::log;

/// The presence key a hosting copy sets.
const PRESENCE: &str = "photon";
/// How long the first Photon lookup waits for the LAN to show an existing host.
const DISCOVERY_WAIT: Duration = Duration::from_secs(3);
/// How long a split-screen copy waits for another slot's host presence after `AddrInUse`.
const SPLIT_SCREEN_HOST_WAIT: Duration = Duration::from_secs(2);

/// Whether `host` is one of Photon Cloud's (name server, regional masters and game
/// servers, and the China cloud).
pub fn is_photon_host(host: &str) -> bool {
    let h = host.trim_end_matches('.').as_bytes();
    [
        "exitgames.com",
        "exitgamescloud.com",
        "exitgames.net",
        "photonengine.io",
        "photonengine.com",
        "photonengine.cn",
    ]
    .iter()
    .any(|d| {
        let db = d.as_bytes();
        let Some(start) = h.len().checked_sub(db.len()) else {
            return false;
        };
        let suffix_ok = h.get(start..).is_some_and(|s| s.eq_ignore_ascii_case(db));
        let boundary_ok = start == 0 || start.checked_sub(1).and_then(|i| h.get(i)) == Some(&b'.');
        suffix_ok && boundary_ok
    })
}

pub(crate) use crate::sys::lock_order::lock_sdk;

/// Returns whether Photon LAN interception is enabled for this session.
pub fn wanted() -> bool {
    crate::net::enabled()
        && !crate::net::skip("photon")
        && crate::config::HookConfig::global().sdk.photon != Some(false)
        && !crate::modes::official("photon")
}

/// Whether this game has looked up Photon (it joins rooms by code).
static USED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Returns whether this game has resolved a Photon host lookup.
pub fn in_use() -> bool {
    USED.load(std::sync::atomic::Ordering::Relaxed)
}

/// The addresses lookups of Photon's hosts were given (a connection to one on a
/// `wss://` port is served by wss.rs).
static GIVEN: Mutex<Vec<Ipv4Addr>> = Mutex::new("photon.given", Vec::new());
static ANY_GIVEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn note_given(ip: Ipv4Addr) {
    let mut g = lock_sdk(&GIVEN, "photon.given");
    if !g.contains(&ip) {
        g.push(ip);
    }
    ANY_GIVEN.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Whether a lookup of a Photon host was given `ip`.
pub fn gave(ip: Ipv4Addr) -> bool {
    ANY_GIVEN.load(std::sync::atomic::Ordering::Relaxed)
        && lock_sdk(&GIVEN, "photon.given").contains(&ip)
}

/// Whether `dest` is a Photon server endpoint (UDP, TCP, `ws://`, or `wss://`) at an
/// address PeerParty's Photon layer gave out. Those ports are served by PeerParty's own
/// `0.0.0.0` sockets (or local HTTPS terminator for `wss://`), not by a game socket
/// bound to a `vlan` slot's backing IP, so `vlan` lets them pass through to `ipfwd`.
pub fn is_server_target(dest: std::net::SocketAddrV4, is_udp: bool) -> bool {
    if !gave(*dest.ip()) {
        return false;
    }
    let port = dest.port();
    if is_udp {
        server::PORTS.iter().flatten().any(|&p| p == port)
            || port == server::CHAT_UDP_PORT
            || port == server::STUN_UDP_PORT
    } else {
        server::TCP_PORTS.contains(&port)
            || server::WS_PORTS.contains(&port)
            || port == server::WS_NAME_PORT_OLD
            || port == server::CHAT_TCP_PORT
            || port == server::CHAT_WS_PORT
            || wss::PORTS.contains(&port)
    }
}

mod rooms;

use rooms::peer_at;
#[cfg(test)]
use rooms::{RoomSnap, is_voice_room, pick_local_room, select_hosted_room};
pub use rooms::{RoomView, local_room, room_view};
pub(crate) use rooms::{from_this_pc, joined_locally, left, room_changed};

#[derive(Default)]
enum HostState {
    #[default]
    Idle,
    /// Our own servers, kept alive for the process's life.
    Running(#[expect(dead_code, reason = "keeps local Photon server alive")] host::Host),
    /// Another copy on this PC (or a local Photon server) already holds the ports.
    ExistingLocal,
    /// Starting them failed; don't retry on every lookup.
    Failed,
}

#[derive(Default)]
struct State {
    host: HostState,
    /// The first lookup already waited for discovery.
    waited: bool,
    /// Whether we currently advertise `photon=host` in LAN presence.
    advertising: bool,
}

static STATE: Mutex<State> = Mutex::new(
    "photon.state",
    State {
        host: HostState::Idle,
        waited: false,
        advertising: false,
    },
);

fn local_target(state: &HostState, ip: Ipv4Addr) -> Option<(IpAddr, String)> {
    match state {
        HostState::Running(_) => Some((IpAddr::V4(ip), "PeerParty's Photon servers".into())),
        HostState::ExistingLocal => {
            Some((IpAddr::V4(ip), "Photon servers already on this PC".into()))
        }
        HostState::Idle | HostState::Failed => None,
    }
}

/// The address a lookup of `host` should resolve to instead, as text, or None to
/// leave the lookup alone.
pub fn redirect(host: &str) -> Option<String> {
    if !is_photon_host(host) || !wanted() {
        return None;
    }
    let (ip, whose) = target()?;
    USED.store(true, std::sync::atomic::Ordering::Relaxed);
    if let IpAddr::V4(v4) = ip {
        note_given(v4);
    }
    let trimmed = host.trim_end_matches('.');
    let h: std::borrow::Cow<'_, str> = if trimmed.bytes().any(|b| b.is_ascii_uppercase()) {
        std::borrow::Cow::Owned(trimmed.to_ascii_lowercase())
    } else {
        std::borrow::Cow::Borrowed(trimmed)
    };
    crate::log::throttled_key(("photon redirect", h.as_ref(), ip), 2, |n| {
        log!("photon {h} -> {ip} ({whose}) n={n}");
    });
    Some(ip.to_string())
}

/// A peer that says it hosts Photon.
#[derive(Clone, Debug)]
struct Candidate {
    id: PeerId,
    name: String,
    /// Its LAN address, when it's on the LAN.
    direct: Option<IpAddr>,
    /// The address games are given for it otherwise (its stand-in, for an internet peer).
    shown: Option<IpAddr>,
    /// A public player (a stranger from public sessions), or one whose path isn't known.
    public: bool,
}

/// The host chosen: who, where games reach it, its name, and whether it's a public
/// player.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ChosenHost {
    id: PeerId,
    ip: IpAddr,
    name: String,
    public: bool,
}

/// The host to use: a LAN host if there is one, else (only while the typed-IP forwarder
/// runs, which is what makes a synthetic peer address lead somewhere) an internet host,
/// a room player's before a public player's: a stranger never becomes the server for
/// friends who have one of their own. The lowest peer id within each, which everyone
/// who sees them alike agrees on. While the forwarder runs, both LAN and internet hosts
/// are reached at their RFC 1918 virtual LAN address (`10.240.0.0/12`) through `ipfwd`:
/// `vlan` passes Photon server endpoints through to `ipfwd` so PeerParty's `0.0.0.0`
/// Photon sockets work identically across split-screen and remote peers, and third-party
/// Winsock filters that only permit private LAN ranges never block them.
fn pick_host(hosts: Vec<Candidate>, forwarding: bool) -> Option<ChosenHost> {
    let lan = hosts
        .iter()
        .filter_map(|c| {
            let direct = c.direct?;
            let ip = if forwarding {
                IpAddr::V4(peerparty_core::fwd::Forwarder::vlan_address_of(c.id))
            } else {
                direct
            };
            Some((c, ip, false))
        })
        .min_by_key(|(c, _, _)| c.id);
    lan.or_else(|| {
        if !forwarding {
            return None;
        }
        hosts
            .iter()
            .filter(|c| c.direct.is_none())
            .filter_map(|c| match c.shown {
                Some(IpAddr::V4(v4)) if peerparty_core::fwd::is_routable(v4) => Some((
                    c,
                    IpAddr::V4(peerparty_core::fwd::Forwarder::vlan_address_of(c.id)),
                    c.public,
                )),
                _ => None,
            })
            .min_by_key(|(c, _, public)| (*public, c.id))
    })
    .map(|(c, ip, public)| ChosenHost {
        id: c.id,
        ip,
        name: c.name.clone(),
        public,
    })
}

/// Whether a locally running Photon host (`me`) should yield to `chosen` from
/// `peer_host()`. Yields to any non-public (LAN or room) peer with a lower `PeerId`,
/// and never yields to a public stranger. Clearing our `photon=host` presence when
/// yielding ensures LAN peers converge on the same lower-id host too.
fn should_yield_to(me: PeerId, chosen: &ChosenHost) -> bool {
    !chosen.public && chosen.id < me
}

/// Whether the local Photon primary UDP port is currently free to bind.
fn local_port_free(bind: Ipv4Addr, port: u16) -> bool {
    UdpSocket::bind(SocketAddr::new(IpAddr::V4(bind), port)).is_ok()
}

/// A peer that hosts Photon, as `pick_host` chooses among those that say so.
fn peer_host() -> Option<ChosenHost> {
    let lan = crate::net::lan()?;
    let hosts = lan
        .peers()
        .into_iter()
        .filter(|(id, _)| {
            lan.presence(*id)
                .iter()
                .any(|(k, v)| k == PRESENCE && v == "host")
        })
        .map(|(id, name)| {
            let trust = lan.peer_trust(id);
            let direct = if trust == Some(peerparty_core::Trust::Lan) {
                lan.peer_direct_ip(id)
            } else {
                None
            };
            let public = !matches!(
                trust,
                Some(peerparty_core::Trust::Lan | peerparty_core::Trust::Room)
            );
            Candidate {
                id,
                name,
                direct,
                shown: lan.peer_ip(id),
                public,
            }
        })
        .collect();
    pick_host(hosts, crate::net::ipfwd::active())
}

/// Polls `probe` every 100 ms until it returns `Some` or `timeout` elapses.
fn wait_for_peer_host(
    timeout: Duration,
    mut probe: impl FnMut() -> Option<ChosenHost>,
) -> Option<ChosenHost> {
    let until = Instant::now() + timeout;
    loop {
        if let Some(chosen) = probe() {
            return Some(chosen);
        }
        if Instant::now() >= until {
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn target() -> Option<(IpAddr, String)> {
    let lan = crate::net::lan();
    let should_wait = {
        let mut st = lock_sdk(&STATE, "photon.state");
        if !st.waited {
            st.waited = true;
            lan.is_some()
        } else {
            false
        }
    };
    if should_wait {
        // Release `STATE` while waiting so concurrent `redirect()` / `STATE` callers aren't blocked.
        let _ = wait_for_peer_host(DISCOVERY_WAIT, peer_host);
    }
    if let Some(chosen) = peer_host() {
        let mut st = lock_sdk(&STATE, "photon.state");
        let running = matches!(st.host, HostState::Running(_));
        // Never yield to a public stranger while we host; yield to lower-id non-public peers.
        if !running || lan.is_some_and(|l| should_yield_to(l.me(), &chosen)) {
            let clear_adv = running && st.advertising;
            if clear_adv {
                st.advertising = false;
            }
            drop(st);
            if clear_adv {
                crate::net::set_presence(PRESENCE, vec![]);
                log!("photon: yielding host to lower-id peer {}", chosen.name);
            }
            return Some((chosen.ip, format!("Photon servers on {}", chosen.name)));
        }
    }
    let bind = crate::config::HookConfig::global()
        .sdk
        .photon_ip
        .unwrap_or_else(peerparty_core::bind_ip);
    let was_existing = matches!(
        lock_sdk(&STATE, "photon.state").host,
        HostState::ExistingLocal
    );
    let port_free = was_existing && local_port_free(bind, server::PORTS[0][0]);
    let (found, set_adv) = {
        let mut st = lock_sdk(&STATE, "photon.state");
        if port_free && matches!(st.host, HostState::ExistingLocal) {
            log!("photon: port {} free; starting host", server::PORTS[0][0]);
            st.host = HostState::Idle;
        }
        if let Some(found) = local_target(&st.host, own_ip()) {
            let adv = matches!(st.host, HostState::Running(_)) && !st.advertising;
            if adv {
                st.advertising = true;
            }
            (Some(found), adv)
        } else if matches!(st.host, HostState::Failed) {
            return None;
        } else {
            (None, false)
        }
    };
    if let Some(found) = found {
        if set_adv {
            crate::net::set_presence(PRESENCE, vec![(PRESENCE.into(), "host".into())]);
        }
        return Some(found);
    }
    if bind != peerparty_core::bind_ip() {
        log!("photon: serving on {bind} (PEERPARTY_PHOTON_IP)");
    }
    let peer_id = |addr| crate::net::lan().and_then(|l| peer_at(l, addr));
    let opts = host::Options::standard(
        IpAddr::V4(bind),
        Box::new(advertise),
        Box::new(move |addr| peer_id(addr).map(|p| p.0)),
        Arc::new(move |addr: SocketAddr| addr.ip().is_loopback() || peer_id(addr).is_some()),
        Arc::new(|s: &str| log!("{s}")),
    );
    match host::Host::start(opts) {
        Ok(h) => {
            let (installed, extra_host) = {
                let mut st = lock_sdk(&STATE, "photon.state");
                if matches!(st.host, HostState::Running(_)) {
                    (false, Some(h))
                } else {
                    st.host = HostState::Running(h);
                    st.advertising = true;
                    (true, None)
                }
            };
            drop(extra_host);
            if installed {
                crate::net::set_presence(PRESENCE, vec![(PRESENCE.into(), "host".into())]);
                log!("photon servers started; routing LAN peers to this PC");
            }
            Some((IpAddr::V4(own_ip()), "PeerParty's Photon servers".into()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            if crate::net::vlan::active()
                && lan.is_some()
                && let Some(chosen) = wait_for_peer_host(SPLIT_SCREEN_HOST_WAIT, peer_host)
            {
                log!("photon: routing via {} after AddrInUse", chosen.name);
                return Some((chosen.ip, format!("Photon servers on {}", chosen.name)));
            }
            let mut st = lock_sdk(&STATE, "photon.state");
            if let Some(found) = local_target(&st.host, own_ip()) {
                return Some(found);
            }
            st.host = HostState::ExistingLocal;
            log!("photon ports already in use ({e}); using existing servers");
            let msg = "Photon servers already on this PC".into();
            Some((IpAddr::V4(own_ip()), msg))
        }
        Err(e) => {
            let mut st = lock_sdk(&STATE, "photon.state");
            if !matches!(st.host, HostState::Running(_)) {
                st.host = HostState::Failed;
            }
            log!("photon servers could not start: {e}; Photon lookups are left alone");
            None
        }
    }
}

/// The loopback address this PC's own clients reach the servers at: 127.0.0.1, or
/// `PEERPARTY_PHOTON_IP`'s.
fn own_ip() -> Ipv4Addr {
    crate::config::HookConfig::global()
        .sdk
        .photon_ip
        .unwrap_or(Ipv4Addr::LOCALHOST)
}

/// The address of this PC that a client at `client` reaches.
fn advertise(client: SocketAddr) -> String {
    let me = crate::net::lan().map(|l| l.me());
    let remote = crate::net::ipfwd::forwarded_peer(client).is_some()
        || crate::net::vlan::other_slot_peer_for_backing(client.ip()).is_some();
    advertise_for(client, remote.then_some(()).and(me))
}

/// `forwarded_for` is our own id when the client is another peer coming through the
/// forwarder or another local split-screen slot coming through virtual LAN: it reaches
/// us at our RFC 1918 virtual LAN address (`10.240.0.0/12`), the same address on every
/// PC. Otherwise loopback for this PC, else the local address the OS routes to the
/// client on (no packet is sent).
fn advertise_for(client: SocketAddr, forwarded_for: Option<PeerId>) -> String {
    if let Some(me) = forwarded_for {
        return peerparty_core::fwd::Forwarder::vlan_address_of(me).to_string();
    }
    let client = client.ip();
    if client.is_loopback() {
        return own_ip().to_string();
    }
    UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
        .and_then(|s| {
            s.connect(SocketAddr::new(client, server::PORTS[0][1]))?;
            s.local_addr()
        })
        .map(|a| a.ip().to_string())
        .unwrap_or_else(|_| "127.0.0.1".into())
}

#[cfg(test)]
mod glue_tests;
