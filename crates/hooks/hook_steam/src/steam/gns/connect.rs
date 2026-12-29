//! Connection establishment, local listen matching, loopback pairing, and IP listener discovery.

use std::time::Instant;

use peerparty_core::{Lan, PeerId};

use crate::log;
use crate::steam::lan::{my_steam_id, peer_of};

use super::state::{
    CB_STATUS, CONNECTING, CreateOpts, END_NO_CONNECTION, KEY_GS_IP_PORTS, KEY_IP_PORTS, Listen,
    PROBLEM, STATE, State, Wait, lan, local_id, new_conn, new_handle, set_state,
};
use super::types::{IpAddr, ip_addr};

/// Finds a local listen socket for `kind` ("p2p" or "ip") and `port`, preferring an exact
/// port match over a port-0 wildcard (when `allow_wildcard` is true) and preferring
/// `prefer_server` (game server vs. client) when set.
pub(in crate::steam) fn find_local_listen(
    s: &State,
    kind: &str,
    port: i64,
    prefer_server: Option<bool>,
    allow_wildcard: bool,
) -> Option<(u32, usize, Option<i64>, bool)> {
    let exact = |l: &Listen| match kind {
        // Out of range doesn't wrap onto another port (65536 isn't port 0).
        "p2p" => i32::try_from(port).is_ok_and(|p| l.p2p_port == Some(p)),
        "ip" => u16::try_from(port).is_ok_and(|p| l.ip_port == Some(p)),
        _ => false,
    };
    let wildcard = |l: &Listen| {
        allow_wildcard && kind == "ip" && u16::try_from(port).is_ok() && l.ip_port == Some(0)
    };
    let pick = |pred: &dyn Fn(&Listen) -> bool| -> Option<(u32, usize, Option<i64>, bool)> {
        if let Some(want) = prefer_server
            && let Some((h, l)) = s.listens.iter().find(|(_, l)| l.server == want && pred(l))
        {
            return Some((*h, l.status_cb, l.user_data, l.server));
        }
        s.listens
            .iter()
            .find(|(_, l)| pred(l))
            .map(|(h, l)| (*h, l.status_cb, l.user_data, l.server))
    };
    pick(&exact).or_else(|| pick(&wildcard))
}

pub(in crate::steam) fn is_local_ip_with(
    ip: std::net::Ipv4Addr,
    own_virtual_ip: Option<std::net::Ipv4Addr>,
    local_ip: std::net::Ipv4Addr,
    public_ip: u32,
) -> bool {
    ip.is_loopback()
        || ip.is_unspecified()
        || own_virtual_ip == Some(ip)
        || ip == local_ip
        || (public_ip != 0 && u32::from(ip) == public_ip)
}

/// Whether `ip` refers to this host (loopback, unspecified, our virtual LAN IPv4, our LAN
/// IPv4, or the IP reported by ISteamGameServer::GetPublicIP).
pub(in crate::steam) fn is_local_ip(ip: std::net::Ipv4Addr) -> bool {
    is_local_ip_with(
        ip,
        crate::net::vlan::own_virtual_ip(),
        crate::steam::gs::local_ipv4(),
        crate::steam::gs::public_ip_v4(),
    )
}

pub(in crate::steam) struct LoopbackConnectParams {
    pub socket: String,
    pub client_opts: CreateOpts,
    pub addr: IpAddr,
    pub client_server: bool,
    pub remote_id: u64,
    pub listen_h: u32,
    pub listen_cb: usize,
    pub listen_user_data: Option<i64>,
    pub listen_server: bool,
}

/// Connects a client and a listen socket in the same process (listen-server host joining
/// itself) using paired local queues, following the normal Connecting -> AcceptConnection
/// -> Connected -> CloseConnection lifecycle.
pub(in crate::steam) fn connect_loopback(s: &mut State, params: LoopbackConnectParams) -> u32 {
    let LoopbackConnectParams {
        socket,
        client_opts,
        addr,
        client_server,
        remote_id,
        listen_h,
        listen_cb,
        listen_user_data,
        listen_server,
    } = params;
    let global = s.global.get(&CB_STATUS).copied().unwrap_or(0);
    let hc = new_handle(s);
    let hs = new_handle(s);
    if hc == 0 || hs == 0 {
        return 0;
    }
    let mut cc = new_conn(None, socket.clone(), 0, client_opts.status_cb, addr);
    cc.user_data = client_opts.user_data.or(s.default_user_data).unwrap_or(-1);
    cc.pair = Some(hs);
    cc.server = client_server;
    cc.remote_id = if remote_id != 0 {
        remote_id
    } else {
        local_id(listen_server)
    };
    let scb = if listen_cb != 0 { listen_cb } else { global };
    let mut cs = new_conn(None, socket.clone(), listen_h, scb, addr);
    cs.user_data = listen_user_data.or(s.default_user_data).unwrap_or(-1);
    cs.pair = Some(hc);
    cs.server = listen_server;
    cs.remote_id = local_id(client_server);
    s.conns.insert(hc, cc);
    s.conns.insert(hs, cs);
    set_state(s, hc, CONNECTING);
    set_state(s, hs, CONNECTING);
    log!(
        "steam-lan gns loopback {hc:#x} <-> {hs:#x} on {socket}{}",
        if listen_server { " (game server)" } else { "" }
    );
    hc
}

/// Only peers currently connected to the LAN (or ourselves, for local loopback) can open
/// a channel immediately; a cached `PeerId` for a departed peer would otherwise leave the
/// connection stuck in `CONNECTING` forever after `lan.accept` drops the request.
pub(in crate::steam) fn resolve_online_peer(
    peer: Option<PeerId>,
    lan: Option<&Lan>,
) -> Option<PeerId> {
    let lan = lan?;
    peer.filter(|&p| p == lan.me() || lan.peer_ip(p).is_some())
}

/// Starts an outgoing connection on `socket` to `peer` (or a failed one without).
/// `server`: made through a game server's interface; `remote_id`: the SteamID there
/// when not the player's (0).
/// `wait_for`: an IP connection with nobody listening there yet waits for them (see
/// IP_WAIT) instead of failing at once.
pub(in crate::steam) fn connect(
    peer: Option<PeerId>,
    socket: String,
    opts: CreateOpts,
    addr: IpAddr,
    server: bool,
    remote_id: u64,
    wait_for: Option<Wait>,
) -> u32 {
    crate::steam::gs::note_join_activity();
    let _ = my_steam_id();
    let lan = lan();
    let peer = resolve_online_peer(peer, lan);
    let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
    let h = new_handle(&mut s);
    if h == 0 {
        return 0;
    }
    let mut c = new_conn(peer, socket.clone(), 0, opts.status_cb, addr);
    c.user_data = opts.user_data.or(s.default_user_data).unwrap_or(-1);
    c.server = server;
    c.remote_id = remote_id;
    s.conns.insert(h, c);
    set_state(&mut s, h, CONNECTING);
    match (peer, lan, wait_for) {
        (Some(p), Some(lan), _) => {
            drop(s);
            lan.accept(p, &socket);
            log!("steam-lan gns connecting {h:#x} to {p} on {socket}");
        }
        (None, Some(_), Some(wait)) => {
            // A join right as the game starts (a "join IP", or an invite's SteamID,
            // before the host's presence arrived): tick() looks again until IP_WAIT
            // is up.
            if let Some(c) = s.conns.get_mut(&h) {
                c.waiting = Some((wait, Instant::now() + IP_WAIT));
            }
            log!(
                "steam-lan gns connect {h:#x} on {socket}: nobody there yet ({wait:?}), waiting up to {}s",
                IP_WAIT.as_secs()
            );
        }
        _ => {
            if let Some(c) = s.conns.get_mut(&h) {
                c.end_reason = END_NO_CONNECTION;
                c.end_debug = "No LAN player there".into();
            }
            set_state(&mut s, h, PROBLEM);
            log!("steam-lan gns connect {h:#x} on {socket}: nobody on the LAN there");
        }
    }
    h
}

/// How long a ConnectByIPAddress waits for someone listening at that port to show up.
pub(in crate::steam) const IP_WAIT: std::time::Duration = std::time::Duration::from_secs(8);

/// IP connections waiting for a listener: connect the ones whose listener has shown up,
/// fail the ones whose time is up.
pub(in crate::steam) fn retry_waiting() {
    let Some(lan) = lan() else { return };
    let waiting: Vec<(u32, Wait, Instant)> = {
        let s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
        s.conns
            .iter()
            .filter_map(|(h, c)| c.waiting.map(|(w, until)| (*h, w, until)))
            .collect()
    };
    if waiting.is_empty() {
        return;
    }
    let now = Instant::now();
    for (h, wait, until) in waiting {
        let (peer, remote) = match wait {
            Wait::Ip(ip, port) => {
                let peer = find_ip_listener(ip, port);
                (peer, peer.map_or(0, |p| ip_listener_server(p, port)))
            }
            Wait::Steam(id) => (
                resolve_online_peer(peer_of(id), Some(lan)),
                if crate::steam::gs::is_server(id) {
                    id
                } else {
                    0
                },
            ),
        };
        let mut s = crate::steam::lock_sdk(&STATE.inner, "steam.gns.s");
        let Some(c) = s.conns.get_mut(&h) else {
            continue;
        };
        if c.waiting.is_none() || c.state != CONNECTING {
            c.waiting = None;
            continue;
        }
        match peer {
            Some(p) => {
                if matches!(wait, Wait::Steam(_)) {
                    c.addr = ip_addr(lan.peer_ip(p), 0);
                }
                c.waiting = None;
                c.peer = Some(p);
                c.remote_id = remote;
                let socket = c.socket.clone();
                drop(s);
                lan.accept(p, &socket);
                log!("steam-lan gns connecting {h:#x} to {p} on {socket} (found after waiting)");
            }
            None if now >= until => {
                c.waiting = None;
                c.end_reason = END_NO_CONNECTION;
                c.end_debug = "No LAN player there".into();
                let socket = c.socket.clone();
                set_state(&mut s, h, PROBLEM);
                log!(
                    "steam-lan gns connect {h:#x} on {socket}: nobody on the LAN there after {}s",
                    IP_WAIT.as_secs()
                );
            }
            None => {}
        }
    }
}

/// Our IP listen ports, in our LAN presence for ConnectByIPAddress.
pub(in crate::steam) fn ports_presence<'a>(
    listens: impl Iterator<Item = &'a Listen>,
) -> Vec<(String, String)> {
    use std::fmt::Write;
    let (mut all, mut gs) = (String::new(), String::new());
    for l in listens {
        if let Some(p) = l.ip_port {
            if !all.is_empty() {
                all.push(',');
            }
            let _ = write!(all, "{p}");
            if l.server {
                if !gs.is_empty() {
                    gs.push(',');
                }
                let _ = write!(gs, "{p}");
            }
        }
    }
    let mut kv = Vec::new();
    if !all.is_empty() {
        kv.push((KEY_IP_PORTS.to_string(), all));
    }
    if !gs.is_empty() {
        kv.push((KEY_GS_IP_PORTS.to_string(), gs));
    }
    kv
}

/// The LAN player listening on IP port `port` (see `choose_listener`).
pub(in crate::steam) fn find_ip_listener(
    ip: Option<std::net::Ipv4Addr>,
    port: u16,
) -> Option<PeerId> {
    let lan = lan()?;
    let listening: Vec<Listener> = lan
        .peers()
        .into_iter()
        .filter_map(|(p, _)| {
            let presence = lan.presence(p);
            let ports = presence
                .iter()
                .find(|(k, _)| k == KEY_IP_PORTS)
                .map(|(_, v)| v.as_str())?;
            let mut exact = false;
            let mut wildcard = false;
            for entry in ports.split(',') {
                if let Ok(p) = entry.parse::<u16>() {
                    if p == port {
                        exact = true;
                        break;
                    }
                    if p == 0 {
                        wildcard = true;
                    }
                }
            }
            (exact || wildcard).then(|| Listener {
                peer: p,
                exact,
                at_ip: ip.is_some_and(|ip| lan.peer_has_ip(p, std::net::IpAddr::V4(ip))),
            })
        })
        .collect();
    choose_listener(&listening)
}

/// A player listening on the port asked for: `exact` when they announced that port
/// (else they announced "0", a socket on a port of the system's choosing); `at_ip`
/// when the address asked for is theirs.
#[derive(Clone, Copy, Debug)]
pub(in crate::steam) struct Listener {
    pub(super) peer: PeerId,
    pub(super) exact: bool,
    pub(super) at_ip: bool,
}

/// Who an IP connection goes to: the one at the address (on that very port first),
/// else the only one on that port, else the only one on a port of the system's
/// choosing. Several and nothing to tell them apart: nobody, rather than a guess that
/// joins the wrong game (the connection waits, and fails if it stays that way).
pub(in crate::steam) fn choose_listener(c: &[Listener]) -> Option<PeerId> {
    let mut at_ip_best: Option<(bool, PeerId)> = None;
    let mut exact_one: Option<PeerId> = None;
    let mut exact_count = 0usize;
    let mut any_one: Option<PeerId> = None;
    let mut any_count = 0usize;
    for l in c {
        if l.at_ip && at_ip_best.is_none_or(|(ex, _)| l.exact >= ex) {
            at_ip_best = Some((l.exact, l.peer));
        }
        if l.exact {
            exact_one = Some(l.peer);
            exact_count += 1;
        }
        any_one = Some(l.peer);
        any_count += 1;
    }
    if let Some((_, peer)) = at_ip_best {
        return Some(peer);
    }
    if exact_count == 1 {
        exact_one
    } else if exact_count == 0 && any_count == 1 {
        any_one
    } else {
        None
    }
}

pub(in crate::steam) fn lists_port(ports: &str, port: u16) -> bool {
    ports
        .split(',')
        .any(|x| x == "0" || x.parse::<u16>().ok() == Some(port))
}

/// The game server SteamID behind `peer`'s IP listen port `port`, if a game server of
/// theirs listens there, else 0 (the player's own).
pub(in crate::steam) fn ip_listener_server(peer: PeerId, port: u16) -> u64 {
    let Some(lan) = lan() else { return 0 };
    let gs = lan
        .presence(peer)
        .iter()
        .any(|(k, v)| k == KEY_GS_IP_PORTS && lists_port(v, port));
    if gs {
        crate::steam::gs::server_id_of(peer).unwrap_or(0)
    } else {
        0
    }
}
