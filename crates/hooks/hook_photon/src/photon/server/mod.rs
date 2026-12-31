//! Photon name server, master server and game server in one sans-IO state machine.
//!
//! Port of Luxon Server (BSD-3-Clause, see LICENSE-Luxon): `handler_base.cpp`,
//! `handler_nameserver.cpp`, `authentication.cpp`, `peer_persistence.cpp`,
//! `handler_masterserver.cpp`, `handler_gameserver.cpp`, `game.cpp` and `lobby.cpp`,
//! with the operation, parameter, event and error codes from Luxon's
//! `common_codes.hpp`. Every deliberate difference from Luxon comes from how the real
//! Photon Realtime client behaves; the main ones:
//! - Photon Chat is served by the master server: a connection whose Init names the app
//!   "chat" (what ChatClient sends to its front end) gets Chat's operations (chat.rs).
//! - AuthOnce clients get `EncryptionData` (payload encryption + a shared secret) from
//!   the name server and the master/game servers use that secret, as Photon Cloud does.
//! - Game-list updates go out as event 229 (the client treats 229 and 230 alike), every
//!   second instead of every five, and custom lobby properties trigger them too.
//! - A null property value with DeleteNullProps removes the property (Luxon checks the
//!   key instead), unknown byte-keyed room properties (e.g. 243 MaxPlayers as int) are
//!   kept, and expected users expire after 30 s.
//! - Leave doesn't make the server drop the connection; the client disconnects itself
//!   (avoids racing the Leave response with an ENet disconnect).
//! - CheckUserOnJoin only refuses a duplicate user id from the same IP address, so
//!   two LAN PCs that sign in as the same account can still play together.
//!
//! SQL lobbies' filters (JoinRandomGame and GetGameList, WHERE and ORDER BY) are
//! evaluated by sql.rs over the rooms' lobby properties.
//! Inactive players: in a room with a PlayerTTL, an actor whose client drops (or leaves
//! saying it will come back) stays in the room, inactive, for that long, and the same
//! user takes it back with JoinMode Rejoin (Realtime's ReconnectAndRejoin / RejoinRoom).
//! - AuthOnce's expected protocol (195) picks the protocol of the master server address
//!   the name server gives: Realtime v5 signs in over `wss://` (wss.rs brings it here
//!   as a plain WebSocket) and goes on over UDP.
//!
//! Not supported: plugins, webhooks, slice caches. TCP and WebSocket clients
//! are served through host.rs, which turns each connection into an ENet peer of its own:
//! here they're connections on socket indexes 6-8 (TCP) and 9-11 (WebSocket) whose
//! redirects name TCP ports, or `ws://` addresses.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::SocketAddr;

use super::enet::{self, Peer, State};
use super::message::Proto;
use super::value::*;
use crate::util::crypto::random_bytes;

mod auth;
mod game;
mod game_server;
mod master;
mod proto;
mod room_events;

use game::*;
use game_server::{is_custom, uuid_like};
use proto::*;
pub use proto::{
    CHAT_TCP_PORT, CHAT_UDP_PORT, CHAT_WS_PORT, CHAT_WSS_PORT, PORTS, Role, STUN_UDP_PORT,
    TCP_BASE, TCP_PORTS, WS_BASE, WS_NAME_PORT_OLD, WS_PORTS, WSS_BASE, err, ev, flag,
    is_region_ping, is_tcp, is_ws, is_wss, key, op, prop, socket_index, socket_role,
};

/// A datagram to send.
#[derive(Debug, Clone, PartialEq)]
pub struct Out {
    pub sock: usize,
    pub to: SocketAddr,
    pub data: Vec<u8>,
}

pub struct Config {
    /// The UDP ports actually bound, per socket index (normally [`PORTS`]).
    pub ports: [[u16; 3]; 2],
    /// The TCP ports listened on, per role (0 where none).
    pub tcp_ports: [u16; 3],
    /// The WebSocket ports listened on, per role (0 where none).
    pub ws_ports: [u16; 3],
    /// The host part of server addresses handed to a client at `ip`.
    /// The address of this PC to give a client at this address (its other end).
    pub advertise: Box<dyn Fn(std::net::SocketAddr) -> String + Send>,
    /// The PeerParty player behind a client address (this PC's, a LAN player's, an
    /// internet player's through the forwarder), if known.
    pub player: Box<dyn Fn(std::net::SocketAddr) -> Option<Player> + Send>,
    pub log: Box<dyn Fn(&str) + Send>,
}

/// A PeerParty player's id (`PeerId`'s bytes).
pub use super::chat::Player;

/// `PEERPARTY_PHOTON_TRACE=1`: game server operations, events and Fusion packets go to
/// the log (for finding why a game leaves a room).
fn trace() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::config::HookConfig::global().log.photon_trace)
}

/// Fusion's packets are logged without the variable too, the first 80 of a run: a
/// Shared mode session that fails, fails in its first few (one seen left 7 ms after its
/// connection was accepted).
fn fusion_trace() -> bool {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    trace() || N.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 80
}

/// A packet's length and first 160 bytes, in hex.
fn head(b: &[u8]) -> String {
    super::fusion::hex_head(b, 160)
}

fn resp(code: u8, ret: i16, debug: Option<&str>, params: Params) -> Response {
    Response {
        code,
        ret,
        debug: debug.map(str::to_owned),
        params,
    }
}

fn random_string(n: usize, charset: &[u8]) -> String {
    if charset.is_empty() {
        return String::new();
    }
    let mut s = String::with_capacity(n);
    for b in random_bytes(n) {
        if let Some(&ch) = charset.get(b as usize % charset.len()) {
            s.push(ch as char);
        }
    }
    s
}

fn new_token() -> String {
    random_string(
        32,
        b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz",
    )
}

pub struct Server {
    cfg: Config,
    conns: HashMap<u64, Conn>,
    by_addr: HashMap<(usize, SocketAddr), u64>,
    next_conn: u64,
    next_peer_id: [i16; WSS_BASE + 3],
    tokens: HashMap<String, Persist>,
    games: HashMap<GameKey, Game>,
    lobbies: HashMap<LobbyKey, Lobby>,
    chat: super::chat::Chat,
    last_list: i64,
    last_stats: i64,
    web_rpc_logs: u32,
    out: Vec<Out>,
}

impl Server {
    pub fn new(cfg: Config) -> Server {
        Server {
            cfg,
            conns: HashMap::new(),
            by_addr: HashMap::new(),
            next_conn: 1,
            next_peer_id: [0; WSS_BASE + 3],
            tokens: HashMap::new(),
            games: HashMap::new(),
            lobbies: HashMap::new(),
            chat: super::chat::Chat::default(),
            last_list: 0,
            last_stats: 0,
            web_rpc_logs: 0,
            out: Vec::new(),
        }
    }

    fn log(&self, s: &str) {
        (self.cfg.log)(s);
    }

    /// Tells the overlay who is in this room now (an empty room is gone).
    fn publish_room(&self, gk: &GameKey) {
        let Some(g) = self.games.get(gk) else { return };
        let addrs: Vec<SocketAddr> = g
            .actors
            .iter()
            .filter(|a| a.inactive_until.is_none())
            .map(|a| {
                self.conns
                    .get(&a.conn)
                    .map_or(SocketAddr::new(a.ip, 0), |c| c.addr)
            })
            .collect();
        super::room_changed(&gk.0.0, &gk.1, addrs, g.max_players.clamp(0, 255) as u8);
    }

    pub fn connection_count(&self) -> usize {
        self.conns.len()
    }

    pub fn has_conn(&self, sock: usize, addr: SocketAddr) -> bool {
        self.by_addr.contains_key(&(sock, addr))
    }

    fn wss_address(role: Role) -> String {
        match role {
            Role::Name => "wss://ns.photonengine.io:19093".into(),
            Role::Master => "wss://master.photonengine.io:19090".into(),
            Role::Game => "wss://game.photonengine.io:19091".into(),
        }
    }

    fn address(&self, c: &Conn, role: Role) -> String {
        let alt = socket_role(c.sock).1;
        if is_wss(c.sock) {
            return Self::wss_address(role);
        }
        let idx = socket_index(role, false);
        if is_ws(c.sock) {
            let port = self.cfg.ws_ports.get(idx).copied().unwrap_or(0);
            return format!("ws://{}:{port}", (self.cfg.advertise)(c.addr));
        }
        let port = if is_tcp(c.sock) {
            self.cfg.tcp_ports.get(idx).copied().unwrap_or(0)
        } else {
            self.cfg
                .ports
                .get(alt as usize)
                .and_then(|p| p.get(idx))
                .copied()
                .unwrap_or(0)
        };
        format!("{}:{port}", (self.cfg.advertise)(c.addr))
    }

    /// The address of `role`'s server for a client that signed in over a WebSocket
    /// (AuthOnceWss: Realtime v5's default, over `wss://`) and goes on with `protocol`
    /// (AuthOnce's expected protocol: 0 UDP, 1 TCP, 4 WebSocket, 5 secure WebSocket),
    /// else on the one it came on. Clients that arrived over `wss://` stay on `wss://`
    /// unless they explicitly asked for UDP, TCP, or plain `ws://`.
    fn address_for(&self, c: &Conn, role: Role, protocol: Option<u8>) -> String {
        if !is_ws(c.sock) {
            return self.address(c, role);
        }
        let host = (self.cfg.advertise)(c.addr);
        let i = socket_index(role, false);
        match protocol {
            Some(0) => format!("{host}:{}", self.cfg.ports[0].get(i).copied().unwrap_or(0)),
            Some(1) => format!("{host}:{}", self.cfg.tcp_ports.get(i).copied().unwrap_or(0)),
            Some(4) => format!(
                "ws://{host}:{}",
                self.cfg.ws_ports.get(i).copied().unwrap_or(0)
            ),
            Some(5) if is_wss(c.sock) => Self::wss_address(role),
            _ => self.address(c, role),
        }
    }

    /// One datagram that arrived on socket `sock`. Returns what to send now.
    pub fn on_datagram(
        &mut self,
        sock: usize,
        from: SocketAddr,
        data: &[u8],
        now: i64,
    ) -> Vec<Out> {
        let (id, hdr, cmds) = match self.by_addr.get(&(sock, from)).copied() {
            Some(id) => {
                let Some(c) = self.conns.get(&id) else {
                    return Vec::new();
                };
                let Ok((hdr, cmds)) = c.enet.parse_datagram(data) else {
                    return Vec::new();
                };
                (id, hdr, cmds)
            }
            None => {
                let Ok((hdr, cmds)) = enet::parse(data) else {
                    return Vec::new();
                };
                if self.conns.len() >= MAX_CONNS {
                    return Vec::new();
                }
                let Some(n) = self.next_peer_id.get_mut(sock) else {
                    return Vec::new();
                };
                *n = if *n >= 32000 { 1 } else { *n + 1 };
                let Some(peer) = Peer::accept(&hdr, &cmds, *n, now) else {
                    return Vec::new();
                };
                let id = self.next_conn;
                self.next_conn += 1;
                self.conns.insert(
                    id,
                    Conn {
                        sock,
                        addr: from,
                        enet: peer,
                        proto: None,
                        init_app: String::new(),
                        aes: None,
                        token: None,
                        user_id: String::new(),
                        app: None,
                        lobby: None,
                        pending_list: BTreeMap::new(),
                        game: None,
                        actor: 0,
                        left: false,
                        kill_at: None,
                    },
                );
                self.by_addr.insert((sock, from), id);
                (id, hdr, cmds)
            }
        };
        if let Some(c) = self.conns.get_mut(&id) {
            c.enet.handle(&hdr, cmds, now);
        }
        while let Some(d) = self.conns.get_mut(&id).and_then(|c| c.enet.dispatch()) {
            self.on_message(id, d, now);
        }
        self.flush(now)
    }

    /// Timers: resends, pings, timeouts, list updates, stats, expiry.
    pub fn tick(&mut self, now: i64) -> Vec<Out> {
        let due: Vec<u64> = self
            .conns
            .iter()
            .filter(|(_, c)| c.kill_at.is_some_and(|t| now >= t))
            .map(|(i, _)| *i)
            .collect();
        for id in due {
            if let Some(c) = self.conns.get_mut(&id) {
                let (sock, to) = (c.sock, c.addr);
                for d in c.enet.disconnect(now) {
                    self.out.push(Out { sock, to, data: d });
                }
            }
        }
        if now - self.last_list >= LIST_UPDATE_EVERY {
            self.last_list = now;
            self.send_list_updates();
        }
        if now - self.last_stats >= APP_STATS_EVERY {
            self.last_stats = now;
            self.send_app_stats();
        }
        self.expire(now);
        let keys: Vec<GameKey> = self
            .games
            .iter()
            .filter(|(_, g)| g.fusion.is_some())
            .map(|(k, _)| k.clone())
            .collect();
        for gk in keys {
            let mut lines = Vec::new();
            let out = self
                .games
                .get_mut(&gk)
                .and_then(|g| g.fusion.as_mut())
                .map(|f| f.tick(now, &mut lines))
                .unwrap_or_default();
            for l in lines {
                self.log(&l);
            }
            self.send_relay(&gk, out);
        }
        let qkeys: Vec<GameKey> = self
            .games
            .iter()
            .filter(|(_, g)| g.quantum.is_some())
            .map(|(k, _)| k.clone())
            .collect();
        for gk in qkeys {
            let mut lines = Vec::new();
            let out = self
                .games
                .get_mut(&gk)
                .and_then(|g| g.quantum.as_mut())
                .map(|q| q.tick(now, &mut lines))
                .unwrap_or_default();
            for l in lines {
                self.log(&l);
            }
            self.send_quantum(&gk, out);
        }
        self.flush(now)
    }

    pub(super) fn send_quantum(&mut self, gk: &GameKey, out: super::quantum::Out) {
        for ev in out {
            if trace() {
                self.log(&format!(
                    "photon-trace quantum event {} 0 -> {}: {}",
                    ev.code,
                    ev.to,
                    head(&ev.payload)
                ));
            }
            let e = EventMsg {
                code: ev.code,
                params: vec![(key::DATA, Value::Bytes(ev.payload))],
            };
            let channel = if ev.reliable { 1 } else { 0 };
            self.deliver(
                gk,
                0,
                Receivers::Actors(vec![ev.to]),
                &e,
                channel,
                ev.reliable,
            );
        }
    }

    /// Fusion Shared server packets, as event 101 from actor 0 (unreliable).
    fn send_relay(&mut self, gk: &GameKey, out: super::fusion::Out) {
        for (to, packet) in out {
            if fusion_trace() {
                self.log(&format!("photon-trace relay 0 -> {to}: {}", head(&packet)));
            }
            // The sender (actor 0) is said outright: Fusion takes a packet's address from it.
            let params = vec![
                (key::ACTOR_NR, Value::Int(0)),
                (key::DATA, Value::Bytes(packet)),
            ];
            let e = EventMsg {
                code: super::fusion::RELAY_EVENT,
                params,
            };
            self.deliver(gk, 0, Receivers::Actors(vec![to]), &e, 0, false);
        }
    }

    /// When `tick` next has work.
    pub fn next_tick(&self, now: i64) -> i64 {
        let mut t = now + 250;
        for c in self.conns.values() {
            t = t.min(c.enet.next_deadline(now));
            if let Some(k) = c.kill_at {
                t = t.min(k);
            }
        }
        for g in self.games.values() {
            if let Some(n) = g.fusion.as_ref().and_then(|f| f.next_tick(now)) {
                t = t.min(n);
            }
            if let Some(n) = g.quantum.as_ref().and_then(|q| q.next_tick(now)) {
                t = t.min(n);
            }
        }
        t.max(now + 1)
    }

    fn flush(&mut self, now: i64) -> Vec<Out> {
        let mut dead = Vec::new();
        for (id, c) in self.conns.iter_mut() {
            let (sock, to) = (c.sock, c.addr);
            for d in c.enet.flush(now) {
                self.out.push(Out { sock, to, data: d });
            }
            if matches!(c.enet.state, State::Disconnected | State::TimedOut) {
                dead.push(*id);
            }
        }
        for id in dead {
            self.drop_conn(id, now);
        }
        // Leave events from dropped players.
        for c in self.conns.values_mut() {
            let (sock, to) = (c.sock, c.addr);
            if c.enet.has_outgoing() {
                for d in c.enet.flush(now) {
                    self.out.push(Out { sock, to, data: d });
                }
            }
        }
        std::mem::take(&mut self.out)
    }

    fn drop_conn(&mut self, id: u64, now: i64) {
        let Some(mut c) = self.conns.remove(&id) else {
            return;
        };
        self.by_addr.remove(&(c.sock, c.addr));
        let why = if c.enet.state == State::TimedOut {
            "timed out"
        } else {
            "disconnected"
        };
        self.log(&format!(
            "photon: {} client {} {why}",
            c.role().label(),
            peerparty_core::redact::RedactedLanAddr::new(c.addr)
        ));
        if let Some(t) = c.token.as_ref().and_then(|t| self.tokens.get_mut(t)) {
            t.refs = t.refs.saturating_sub(1);
            t.released = now;
        }
        if let Some(l) = c.lobby.take().and_then(|k| self.lobbies.get_mut(&k)) {
            l.members.remove(&id);
        }
        for (to, e) in self.chat.gone(id) {
            self.send(to, &Msg::Event(e), 0, true, false);
        }
        if let Some(g) = c.game.clone()
            && c.actor != 0
            && !c.left
        {
            self.actor_gone(&g, c.actor, now, true);
        }
    }

    fn expire(&mut self, now: i64) {
        self.tokens
            .retain(|_, p| p.refs > 0 || now - p.released < TOKEN_GRACE);
        // Inactive actors whose PlayerTTL ran out leave for good.
        let lapsed: Vec<(GameKey, i32)> = self
            .games
            .iter()
            .flat_map(|(k, g)| {
                g.actors
                    .iter()
                    .filter(|a| a.inactive_until.is_some_and(|t| now >= t))
                    .map(move |a| (k.clone(), a.nr))
            })
            .collect();
        for (k, nr) in lapsed {
            self.remove_actor(&k, nr, now);
        }
        let mut gone = Vec::new();
        for (k, g) in self.games.iter_mut() {
            g.expected.retain(|_, t| *t > now);
            if !g.has_active_actors() && now >= g.keep_until {
                gone.push(k.clone());
            }
        }
        for k in gone {
            let Some(g) = self.games.remove(&k) else {
                continue;
            };
            if g.created {
                self.log(&format!("photon: room '{}' closed", k.1));
            }
            if let Some(l) = self.lobbies.get_mut(&g.lobby) {
                l.games.remove(&k.1);
            }
            if g.created && g.visible {
                self.queue_list_change(&g.lobby, &k.1, None);
            }
        }
        self.lobbies
            .retain(|_, l| !l.members.is_empty() || !l.games.is_empty());
    }

    // ------------------------------------------------------------ sending

    fn send(&mut self, id: u64, msg: &Msg, channel: u8, reliable: bool, encrypt: bool) {
        let Some(c) = self.conns.get_mut(&id) else {
            return;
        };
        let Some(p) = c.proto else { return };
        let key = if encrypt && !c.enet.is_datagram_encrypted() {
            c.aes.as_ref()
        } else {
            None
        };
        match p.encode(msg, key) {
            Ok(bytes) => {
                c.enet.send(channel, &bytes, reliable, false);
            }
            Err(e) => {
                let s = format!(
                    "photon: couldn't encode a message for {}: {e}",
                    peerparty_core::redact::RedactedLanAddr::new(c.addr)
                );
                self.log(&s);
            }
        }
    }

    fn respond(&mut self, id: u64, r: Response, channel: u8, encrypt: bool) {
        self.send(id, &Msg::Response(r), channel, true, encrypt);
    }

    /// Kick after the response has had time to arrive.
    fn kill_later(&mut self, id: u64, now: i64) {
        if let Some(c) = self.conns.get_mut(&id) {
            c.kill_at = Some(now + 500);
        }
    }
}

#[cfg(test)]
mod tests;
