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
pub type Player = [u8; 16];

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
    let hex: Vec<String> = b.iter().take(160).map(|x| format!("{x:02x}")).collect();
    format!(
        "{} bytes {}{}",
        b.len(),
        hex.join(" "),
        if b.len() > 160 { " ..." } else { "" }
    )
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
    random_bytes(n)
        .iter()
        .map(|b| charset[*b as usize % charset.len()] as char)
        .collect()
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
        (self.cfg.log)(s)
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
        if is_ws(c.sock) {
            return format!(
                "ws://{}:{}",
                (self.cfg.advertise)(c.addr),
                self.cfg.ws_ports[socket_index(role, false)]
            );
        }
        let port = if is_tcp(c.sock) {
            self.cfg.tcp_ports[socket_index(role, false)]
        } else {
            self.cfg.ports[alt as usize][socket_index(role, false)]
        };
        format!("{}:{}", (self.cfg.advertise)(c.addr), port)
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
            Some(0) => format!("{host}:{}", self.cfg.ports[0][i]),
            Some(1) => format!("{host}:{}", self.cfg.tcp_ports[i]),
            Some(4) => format!("ws://{host}:{}", self.cfg.ws_ports[i]),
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
            c.addr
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
                let s = format!("photon: couldn't encode a message for {}: {e}", c.addr);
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
mod tests {
    use super::*;
    use std::net::IpAddr;

    fn actor(nr: i32, user: &str, player: Option<Player>, inactive: bool) -> Actor {
        Actor {
            conn: 0,
            nr,
            props: Table::default(),
            groups: [1, 0, 0, 0],
            user_id: user.into(),
            ip: IpAddr::from([127, 0, 0, 1]),
            player,
            inactive_until: inactive.then_some(60_000),
        }
    }

    #[test]
    fn only_the_player_an_actor_was_takes_it_back() {
        let mut g = Game::new(((String::new(), String::new()), String::new(), 0), 0);
        g.created = true;
        let (alice, mallory) = ([1u8; 16], [2u8; 16]);
        g.actors.push(actor(1, "alice", Some(alice), true));
        g.actors.push(actor(2, "nobody-knew", None, true));
        assert_eq!(g.validate_rejoin("alice", Some(alice)), Ok(1));
        assert_eq!(
            g.validate_rejoin("alice", Some(mallory)).unwrap_err().0,
            err::REJOINER_NOT_FOUND,
            "another player with her user id"
        );
        assert_eq!(
            g.validate_rejoin("alice", None).unwrap_err().0,
            err::REJOINER_NOT_FOUND,
            "a client no player is known for"
        );
        // An actor that joined with no player known goes by its user id, as before.
        assert_eq!(g.validate_rejoin("nobody-knew", Some(mallory)), Ok(2));
    }

    fn test_server() -> Server {
        Server::new(Config {
            ports: PORTS,
            tcp_ports: TCP_PORTS,
            ws_ports: WS_PORTS,
            advertise: Box::new(|_| "127.0.0.1".into()),
            player: Box::new(|_| None),
            log: Box::new(|_| {}),
        })
    }

    fn dummy_conn(sock: usize, port: u16, app: &str, user_id: &str) -> Conn {
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        let mut enet = Peer::connect(1, 2, 0);
        let _ = enet.flush(0);
        enet.state = State::Connected;
        Conn {
            sock,
            addr,
            enet,
            proto: Some(Proto::V18),
            init_app: String::new(),
            aes: None,
            token: Some(format!("tok-{port}")),
            user_id: user_id.into(),
            app: Some((app.into(), "1.0".into())),
            lobby: None,
            pending_list: BTreeMap::new(),
            game: None,
            actor: 0,
            left: false,
            kill_at: None,
        }
    }

    #[test]
    fn find_friends_is_scoped_to_caller_app_id() {
        let mut srv = test_server();
        let master_sock = socket_index(Role::Master, false);
        let game_sock = socket_index(Role::Game, false);

        srv.conns
            .insert(1, dummy_conn(master_sock, 40001, "app-a", "alice"));
        let mut bob_same = dummy_conn(game_sock, 40002, "app-a", "bob");
        bob_same.actor = 1;
        bob_same.game = Some((("app-a".into(), "1.0".into()), "room-a".into()));
        srv.conns.insert(2, bob_same);

        let mut carol_other = dummy_conn(game_sock, 40003, "app-b", "carol");
        carol_other.actor = 1;
        carol_other.game = Some((("app-b".into(), "1.0".into()), "room-b".into()));
        srv.conns.insert(3, carol_other);

        let req = Request {
            code: op::FIND_FRIENDS,
            params: vec![(1, Value::Strs(vec!["bob".into(), "carol".into()]))],
        };
        srv.on_find_friends(1, &req);

        let sent = srv.conns.get_mut(&1).unwrap().enet.flush(0);
        assert!(!sent.is_empty(), "FindFriends response should be queued");
        let (_, cmds) = enet::parse(&sent[0]).unwrap();
        let payload = cmds
            .into_iter()
            .find_map(|c| (c.ch == 0 && !c.payload.is_empty()).then_some(c.payload))
            .unwrap();
        let (Msg::Response(r), _) = Proto::V18.decode(&payload, None).unwrap() else {
            panic!("expected Response");
        };
        assert_eq!(param(&r.params, 1), Some(&Value::Bools(vec![true, false])));
        assert_eq!(
            param(&r.params, 2),
            Some(&Value::Strs(vec!["room-a".into(), String::new()]))
        );
    }

    #[test]
    fn raise_event_with_interest_group_respects_receiver_and_targets() {
        let mut srv = test_server();
        let game_sock = socket_index(Role::Game, false);
        let app = ("app".into(), "1.0".into());
        let gk = (app.clone(), "room".into());
        let mut g = Game::new((app, String::new(), 0), 0);
        g.created = true;
        g.master = 2;

        for nr in 1..=3 {
            let mut c = dummy_conn(game_sock, 41000 + nr as u16, "app", &format!("u{nr}"));
            c.game = Some(gk.clone());
            c.actor = nr;
            srv.conns.insert(nr as u64, c);
            let mut a = actor(nr, &format!("u{nr}"), None, false);
            a.conn = nr as u64;
            // All three actors subscribe to interest group 5.
            a.groups[0] |= 1u64 << 5;
            g.actors.push(a);
        }
        srv.games.insert(gk, g);

        // RaiseEvent from actor 1 to MasterClient (2) in group 5: only actor 2 receives it.
        let req_master = Request {
            code: op::RAISE_EVENT,
            params: vec![
                (key::CODE, Value::Byte(10)),
                (key::GROUP, Value::Byte(5)),
                (key::RECEIVER_GROUP, Value::Byte(2)),
            ],
        };
        srv.on_raise_event(1, req_master, 0, true, 0);
        assert!(!srv.conns[&1].enet.has_outgoing());
        assert!(srv.conns[&2].enet.has_outgoing());
        assert!(!srv.conns[&3].enet.has_outgoing());

        // Drain actor 2's queue, then send to explicit target [3] in group 5: only actor 3 gets it.
        let _ = srv.conns.get_mut(&2).unwrap().enet.flush(0);
        let req_target = Request {
            code: op::RAISE_EVENT,
            params: vec![
                (key::CODE, Value::Byte(11)),
                (key::GROUP, Value::Byte(5)),
                (key::ACTOR_LIST, Value::Ints(vec![3])),
            ],
        };
        srv.on_raise_event(1, req_target, 0, true, 0);
        assert!(!srv.conns[&1].enet.has_outgoing());
        assert!(!srv.conns[&2].enet.has_outgoing());
        assert!(srv.conns[&3].enet.has_outgoing());
    }

    fn decode_msgs(c: &mut Conn) -> Vec<Msg> {
        let mut out = Vec::new();
        for pkt in c.enet.flush(0) {
            let Ok((_, cmds)) = enet::parse(&pkt) else {
                continue;
            };
            for cmd in cmds {
                if !cmd.payload.is_empty()
                    && let Ok((m, _)) = Proto::V18.decode(&cmd.payload, None)
                {
                    out.push(m);
                }
            }
        }
        out
    }

    #[test]
    fn join_or_rejoin_rejoins_inactive_and_falls_back_to_normal_join() {
        let mut srv = test_server();
        let master_sock = socket_index(Role::Master, false);
        let game_sock = socket_index(Role::Game, false);
        let app = ("app".into(), "1.0".into());
        let gk = (app.clone(), "room".into());
        let mut g = Game::new((app.clone(), String::new(), 0), 0);
        g.created = true;
        g.max_players = 4;
        g.last_actor = 1;
        g.actors.push(actor(1, "alice", None, true));
        srv.games.insert(gk.clone(), g);

        // Master: alice rejoins via JoinOrRejoin (2), bob joins normally via JoinOrRejoin (2).
        srv.conns
            .insert(1, dummy_conn(master_sock, 42001, "app", "alice"));
        srv.conns
            .insert(2, dummy_conn(master_sock, 42002, "app", "bob"));
        for id in [1u64, 2u64] {
            let req = Request {
                code: op::JOIN_GAME,
                params: vec![
                    (key::GAME_ID, Value::Str("room".into())),
                    (key::JOIN_MODE, Value::Byte(JOIN_MODE_JOIN_OR_REJOIN)),
                ],
            };
            srv.on_matchmaking(id, &req, 0);
            let msgs = decode_msgs(srv.conns.get_mut(&id).unwrap());
            let Some(Msg::Response(r)) = msgs.first() else {
                panic!("expected response");
            };
            assert_eq!(r.ret, err::OK);
        }

        // GameServer: alice takes back actor 1, bob gets new actor 2.
        let mut gs_alice = dummy_conn(game_sock, 42003, "app", "alice");
        gs_alice.game = Some(gk.clone());
        srv.conns.insert(3, gs_alice);
        let mut gs_bob = dummy_conn(game_sock, 42004, "app", "bob");
        gs_bob.game = Some(gk.clone());
        srv.conns.insert(4, gs_bob);

        let req = Request {
            code: op::JOIN_GAME,
            params: vec![
                (key::GAME_ID, Value::Str("room".into())),
                (key::JOIN_MODE, Value::Byte(JOIN_MODE_JOIN_OR_REJOIN)),
            ],
        };
        srv.on_gs_join(3, &req, 0);
        srv.on_gs_join(4, &req, 0);
        assert_eq!(srv.conns[&3].actor, 1);
        assert_eq!(srv.conns[&4].actor, 2);
        assert!(srv.games[&gk].is_active(1));
        assert!(srv.games[&gk].is_active(2));
    }

    #[test]
    fn lobby_key_preserves_type_and_get_game_list_falls_back_across_version() {
        let mut srv = test_server();
        let master_sock = socket_index(Role::Master, false);
        srv.conns
            .insert(1, dummy_conn(master_sock, 43001, "app", "alice"));
        // Unnamed SqlLobby (type 2).
        let lk = srv.lobby_key(1, &vec![(key::LOBBY_TYPE, Value::Byte(2))]);
        assert_eq!(lk, (("app".into(), "1.0".into()), String::new(), 2));

        // Room in app_version "2.0" unnamed SQL lobby is found from "1.0".
        let v2_lk = (("app".into(), "2.0".into()), String::new(), 2);
        let v2_gk = (("app".into(), "2.0".into()), "sql-room".into());
        let mut g = Game::new(v2_lk.clone(), 0);
        g.created = true;
        g.visible = true;
        g.custom.push((Value::Str("C0".into()), Value::Int(42)));
        srv.games.insert(v2_gk, g);
        srv.lobbies
            .entry(v2_lk)
            .or_default()
            .games
            .insert("sql-room".into());

        let list = srv.game_list_where(&lk, None);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].0, Value::Str("sql-room".into()));
    }

    #[test]
    fn direct_to_master_auth_once_does_not_set_aes_and_settings_sends_lobby_stats() {
        let mut srv = test_server();
        let master_sock = socket_index(Role::Master, false);
        let mut c = dummy_conn(master_sock, 44001, "app", "");
        c.token = None;
        c.app = None;
        srv.conns.insert(1, c);

        let auth_req = Request {
            code: op::AUTHENTICATE_ONCE,
            params: vec![
                (key::APPLICATION_ID, Value::Str("app".into())),
                (key::APP_VERSION, Value::Str("1.0".into())),
                (key::USER_ID, Value::Str("alice".into())),
            ],
        };
        srv.on_op(1, auth_req, 0, true, false, 0);
        assert!(srv.conns[&1].aes.is_none());
        let _ = decode_msgs(srv.conns.get_mut(&1).unwrap());

        // SETTINGS with LOBBY_STATS = true sends ev::LOBBY_STATS.
        let settings_req = Request {
            code: op::SETTINGS,
            params: vec![(key::LOBBY_STATS, Value::Bool(true))],
        };
        srv.on_op(1, settings_req, 0, true, false, 0);
        let msgs = decode_msgs(srv.conns.get_mut(&1).unwrap());
        assert!(
            msgs.iter()
                .any(|m| matches!(m, Msg::Event(e) if e.code == ev::LOBBY_STATS))
        );

        // LOBBY_STATS with LOBBY_NAME only defaults LOBBY_TYPE to 0.
        let lk = (("app".into(), "1.0".into()), "main".into(), 0);
        srv.lobbies.entry(lk).or_default().members.insert(1);
        let ls_req = Request {
            code: op::LOBBY_STATS,
            params: vec![(key::LOBBY_NAME, Value::Strs(vec!["main".into()]))],
        };
        srv.on_lobby_stats(1, &ls_req);
        let msgs = decode_msgs(srv.conns.get_mut(&1).unwrap());
        let Some(Msg::Response(r)) = msgs.first() else {
            panic!("expected lobby stats response");
        };
        assert_eq!(
            param(&r.params, key::LOBBY_NAME),
            Some(&Value::Strs(vec!["main".into()]))
        );
    }

    #[test]
    fn cache_slices_non_zero_group_get_properties_and_change_groups_guard() {
        let mut srv = test_server();
        let game_sock = socket_index(Role::Game, false);
        let app = ("app".into(), "1.0".into());
        let gk = (app.clone(), "room".into());
        let mut g = Game::new((app, String::new(), 0), 0);
        g.created = true;
        g.custom
            .push((Value::Str("map".into()), Value::Str("a".into())));
        let mut a1 = actor(1, "u1", None, false);
        a1.conn = 1;
        a1.props.push((Value::Str("hp".into()), Value::Int(100)));
        a1.groups[0] |= 1u64 << 3;
        g.actors.push(a1);
        srv.games.insert(gk.clone(), g);

        let mut c1 = dummy_conn(game_sock, 45001, "app", "u1");
        c1.game = Some(gk.clone());
        c1.actor = 1;
        srv.conns.insert(1, c1);

        // Cache event in slice 0 on non-zero interest group 3.
        srv.on_raise_event(
            1,
            Request {
                code: op::RAISE_EVENT,
                params: vec![
                    (key::CODE, Value::Byte(1)),
                    (key::CACHE, Value::Byte(4)),
                    (key::GROUP, Value::Byte(3)),
                ],
            },
            0,
            true,
            0,
        );
        assert_eq!(srv.games[&gk].cache.len(), 1);
        assert_eq!(srv.games[&gk].cache[0].slice, 0);
        assert_eq!(srv.games[&gk].cache[0].group, 3);

        // SliceIncreaseIndex -> slice 1, cache event 2.
        srv.on_raise_event(
            1,
            Request {
                code: op::RAISE_EVENT,
                params: vec![(key::CACHE, Value::Byte(10))],
            },
            0,
            true,
            0,
        );
        assert_eq!(srv.games[&gk].cache_slice, 1);
        srv.on_raise_event(
            1,
            Request {
                code: op::RAISE_EVENT,
                params: vec![(key::CODE, Value::Byte(2)), (key::CACHE, Value::Byte(4))],
            },
            0,
            true,
            0,
        );
        // SliceSetIndex -> 5, cache event 3.
        srv.on_raise_event(
            1,
            Request {
                code: op::RAISE_EVENT,
                params: vec![
                    (key::CACHE, Value::Byte(11)),
                    (key::CACHE_SLICE_INDEX, Value::Int(5)),
                ],
            },
            0,
            true,
            0,
        );
        srv.on_raise_event(
            1,
            Request {
                code: op::RAISE_EVENT,
                params: vec![(key::CODE, Value::Byte(3)), (key::CACHE, Value::Byte(4))],
            },
            0,
            true,
            0,
        );
        assert_eq!(srv.games[&gk].cache.len(), 3);

        // SlicePurgeIndex(1) removes only slice 1.
        srv.on_raise_event(
            1,
            Request {
                code: op::RAISE_EVENT,
                params: vec![
                    (key::CACHE, Value::Byte(12)),
                    (key::CACHE_SLICE_INDEX, Value::Int(1)),
                ],
            },
            0,
            true,
            0,
        );
        assert_eq!(
            srv.games[&gk]
                .cache
                .iter()
                .map(|c| c.code)
                .collect::<Vec<_>>(),
            vec![1, 3]
        );

        // SlicePurgeUpToIndex(0) removes slice <= 0, leaving only slice 5 (event 3).
        srv.on_raise_event(
            1,
            Request {
                code: op::RAISE_EVENT,
                params: vec![
                    (key::CACHE, Value::Byte(13)),
                    (key::CACHE_SLICE_INDEX, Value::Int(0)),
                ],
            },
            0,
            true,
            0,
        );
        assert_eq!(
            srv.games[&gk]
                .cache
                .iter()
                .map(|c| c.code)
                .collect::<Vec<_>>(),
            vec![3]
        );

        // GetProperties (op 251) with game + actor filter.
        srv.on_get_properties(
            1,
            &Request {
                code: op::GET_PROPERTIES,
                params: vec![
                    (key::PROPERTIES, Value::Byte(3)),
                    (key::GAME_PROPERTIES, Value::Strs(vec!["map".into()])),
                    (key::PLAYER_PROPERTIES, Value::Strs(vec!["hp".into()])),
                    (key::ACTOR_LIST, Value::Ints(vec![1])),
                ],
            },
        );
        let msgs = decode_msgs(srv.conns.get_mut(&1).unwrap());
        let Some(Msg::Response(r)) = msgs.first() else {
            panic!("expected GetProperties response");
        };
        assert_eq!(r.ret, err::OK);
        let gp = param(&r.params, key::GAME_PROPERTIES)
            .and_then(Value::as_table)
            .unwrap();
        assert_eq!(
            table_get(gp, &Value::Str("map".into())),
            Some(&Value::Str("a".into()))
        );
        assert_eq!(gp.len(), 1);

        // on_change_groups when me == 0 returns OPERATION_INVALID.
        let c2 = dummy_conn(game_sock, 45002, "app", "u2");
        srv.conns.insert(2, c2);
        srv.on_change_groups(
            2,
            &Request {
                code: op::CHANGE_GROUPS,
                params: vec![],
            },
        );
        let msgs = decode_msgs(srv.conns.get_mut(&2).unwrap());
        let Some(Msg::Response(r)) = msgs.first() else {
            panic!("expected ChangeGroups response");
        };
        assert_eq!(r.ret, err::OPERATION_INVALID);
    }

    #[test]
    fn find_friends_options_and_chat_excluded_from_app_stats() {
        let mut srv = test_server();
        let master_sock = socket_index(Role::Master, false);
        let game_sock = socket_index(Role::Game, false);
        let app = ("app".into(), "1.0".into());

        srv.conns
            .insert(1, dummy_conn(master_sock, 46001, "app", "alice"));
        let gk = (app.clone(), "hidden-room".into());
        let mut g = Game::new((app, String::new(), 0), 0);
        g.created = true;
        g.visible = false;
        g.open = true;
        srv.games.insert(gk.clone(), g);

        let mut bob = dummy_conn(game_sock, 46002, "app", "bob");
        bob.actor = 1;
        bob.game = Some(gk);
        srv.conns.insert(2, bob);

        // FindFriends with Visible (0x2) hides bob's invisible room, while Open (0x4) shows it.
        srv.on_find_friends(
            1,
            &Request {
                code: op::FIND_FRIENDS,
                params: vec![(1, Value::Strs(vec!["bob".into()])), (2, Value::Int(0x2))],
            },
        );
        let msgs = decode_msgs(srv.conns.get_mut(&1).unwrap());
        let Some(Msg::Response(r)) = msgs.first() else {
            panic!("expected FindFriends response");
        };
        assert_eq!(param(&r.params, 2), Some(&Value::Strs(vec![String::new()])));

        srv.on_find_friends(
            1,
            &Request {
                code: op::FIND_FRIENDS,
                params: vec![(1, Value::Strs(vec!["bob".into()])), (2, Value::Int(0x4))],
            },
        );
        let msgs = decode_msgs(srv.conns.get_mut(&1).unwrap());
        let Some(Msg::Response(r)) = msgs.first() else {
            panic!("expected FindFriends response");
        };
        assert_eq!(
            param(&r.params, 2),
            Some(&Value::Strs(vec!["hidden-room".into()]))
        );

        // Chat connection on master socket is excluded from APP_STATS.
        srv.conns
            .insert(3, dummy_conn(master_sock, 46003, "app", "chat-user"));
        srv.chat.signed_in(3, "app", "chat-user", None);
        srv.send_app_stats();
        assert!(!srv.conns[&3].enet.has_outgoing());
        let msgs = decode_msgs(srv.conns.get_mut(&1).unwrap());
        let Some(Msg::Event(e)) = msgs.first() else {
            panic!("expected AppStats event");
        };
        assert_eq!(e.code, ev::APP_STATS);
        assert_eq!(
            param(&e.params, key::MASTER_PEER_COUNT),
            Some(&Value::Int(1))
        );
    }

    #[test]
    fn wss_redirects_and_get_regions_keep_wss_scheme() {
        let mut srv = test_server();
        let wss_ns = dummy_conn(WSS_BASE, 47001, "app", "alice");
        let wss_master = dummy_conn(WSS_BASE + 1, 47002, "app", "alice");
        let ws_ns = dummy_conn(WS_BASE, 47003, "app", "bob");
        let udp_ns = dummy_conn(0, 47004, "app", "carol");

        // WSS connections get wss:// hostnames matching *.photonengine.io.
        assert_eq!(
            srv.address(&wss_ns, Role::Master),
            "wss://master.photonengine.io:19090"
        );
        assert_eq!(
            srv.address(&wss_master, Role::Game),
            "wss://game.photonengine.io:19091"
        );

        // AuthOnceWss ExpectedProtocol: 0=UDP, 1=TCP, 4=ws://, 5/None=wss://.
        assert_eq!(
            srv.address_for(&wss_ns, Role::Master, Some(0)),
            "127.0.0.1:5055"
        );
        assert_eq!(
            srv.address_for(&wss_ns, Role::Master, Some(1)),
            "127.0.0.1:4530"
        );
        assert_eq!(
            srv.address_for(&wss_ns, Role::Master, Some(4)),
            "ws://127.0.0.1:9090"
        );
        assert_eq!(
            srv.address_for(&wss_ns, Role::Master, Some(5)),
            "wss://master.photonengine.io:19090"
        );
        assert_eq!(
            srv.address_for(&wss_ns, Role::Master, None),
            "wss://master.photonengine.io:19090"
        );
        assert_eq!(
            srv.address_for(&wss_ns, Role::Game, Some(5)),
            "wss://game.photonengine.io:19091"
        );

        // on_get_regions returns wss:// for WSS, ws:// for plain WS, and ip:port for UDP.
        srv.conns.insert(1, wss_ns);
        srv.conns.insert(2, ws_ns);
        srv.conns.insert(3, udp_ns);
        for (id, want) in [
            (1u64, "wss://master.photonengine.io:19090"),
            (2u64, "ws://127.0.0.1:9090"),
            (3u64, "127.0.0.1:5055"),
        ] {
            srv.on_get_regions(id);
            let msgs = decode_msgs(srv.conns.get_mut(&id).unwrap());
            let Some(Msg::Response(r)) = msgs.first() else {
                panic!("expected GetRegions response for {id}");
            };
            assert_eq!(r.ret, err::OK);
            let Some(Value::Strs(addrs)) = param(&r.params, key::ADDRESS) else {
                panic!("expected address list for {id}");
            };
            assert!(!addrs.is_empty());
            assert!(addrs.iter().all(|a| a == want), "got {addrs:?}");
        }
    }

    #[test]
    fn on_datagram_ignores_out_of_range_socket_index() {
        let mut srv = test_server();
        let peer = SocketAddr::new(IpAddr::from([127, 0, 0, 1]), 47100);
        let mut client = Peer::connect(0x1234_5678, 255, 0);
        let dgs = client.flush(0);
        assert!(!dgs.is_empty());

        assert!(srv.on_datagram(WSS_BASE + 3, peer, &dgs[0], 0).is_empty());
        assert!(!srv.has_conn(WSS_BASE + 3, peer));
        assert_eq!(srv.connection_count(), 0);

        let outs = srv.on_datagram(1, peer, &dgs[0], 0);
        assert!(!outs.is_empty());
        assert!(srv.has_conn(1, peer));
    }

    #[test]
    fn auth_once_datagram_encryption_negotiation_and_fallback() {
        let mut srv = test_server();
        let ns_udp = socket_index(Role::Name, false);
        let ns_wss = WSS_BASE + socket_index(Role::Name, false);
        let ns_tcp = TCP_BASE + socket_index(Role::Name, false);

        for (idx, (sock, expected, req_mode, want_mode, want_hmac)) in [
            (ns_udp, None, 10u8, 10u8, true),
            (ns_udp, None, 11u8, 11u8, true),
            (ns_wss, Some(0u8), 11u8, 11u8, true),
            (ns_udp, None, 13u8, 0u8, false),
            (ns_tcp, None, 10u8, 0u8, false),
            (ns_wss, Some(5u8), 10u8, 0u8, false),
        ]
        .into_iter()
        .enumerate()
        {
            let id = (idx + 1) as u64;
            let mut c = dummy_conn(sock, 48000 + idx as u16, "app", "");
            c.token = None;
            c.app = None;
            srv.conns.insert(id, c);

            let mut params = vec![
                (key::APPLICATION_ID, Value::Str("app".into())),
                (key::APP_VERSION, Value::Str("1.0".into())),
                (key::USER_ID, Value::Str(format!("u{id}"))),
                (key::ENCRYPTION_MODE, Value::Byte(req_mode)),
            ];
            if let Some(ep) = expected {
                params.push((key::EXPECTED_PROTOCOL, Value::Byte(ep)));
            }
            srv.on_op(
                id,
                Request {
                    code: op::AUTHENTICATE_ONCE,
                    params,
                },
                0,
                true,
                false,
                0,
            );
            let msgs = decode_msgs(srv.conns.get_mut(&id).unwrap());
            let Some(Msg::Response(r)) = msgs.first() else {
                panic!("expected AuthOnce response for case {idx}");
            };
            assert_eq!(r.ret, err::OK);
            let Some(Value::Dict(_, entries)) = param(&r.params, key::ENCRYPTION_DATA) else {
                panic!("expected ENCRYPTION_DATA for case {idx}");
            };
            assert_eq!(
                entries
                    .iter()
                    .find(|(k, _)| *k == Value::Byte(0))
                    .map(|(_, v)| v),
                Some(&Value::Byte(want_mode))
            );
            let has_hmac = entries.iter().any(|(k, v)| {
                *k == Value::Byte(2) && matches!(v, Value::Bytes(b) if b.len() == 32)
            });
            assert_eq!(has_hmac, want_hmac, "case {idx}");
        }
    }

    #[test]
    fn master_init_with_datagram_token_encrypts_init_response_without_double_encrypt() {
        let mut srv = test_server();
        let enc = [0x42u8; 32];
        let hmac = [0x24u8; 32];
        srv.tokens.insert(
            "dg-tok".into(),
            Persist {
                app: ("app".into(), "1.0".into()),
                user_id: "alice".into(),
                encryption: Some(Encryption::Datagram {
                    enc,
                    hmac,
                    random_seq: true,
                }),
                invite: None,
                refs: 0,
                released: 0,
            },
        );
        let master_sock = socket_index(Role::Master, false);
        let mut c = dummy_conn(master_sock, 48100, "app", "");
        c.proto = None;
        c.token = None;
        c.app = None;
        srv.conns.insert(1, c);

        // Build an HTTP-style AuthOnce Init payload carrying token "dg-tok" (GpBinaryV18 string: type 7, len 6).
        let mut init =
            b"POST /?init&app=app&clientversion=4.1.0.0&protocol=GpBinaryV18 HTTP/1.1\r\n\r\n"
                .to_vec();
        init.extend_from_slice(&[7, 6]);
        init.extend_from_slice(b"dg-tok");

        srv.on_hello(
            1,
            &enet::Delivery {
                channel: 0,
                reliable: true,
                payload: init,
            },
            10,
        );
        let conn = srv.conns.get_mut(&1).unwrap();
        assert!(conn.enet.is_datagram_encrypted());
        assert!(conn.aes.is_none(), "must not also enable payload AES");
        let dgs = conn.enet.flush(11);
        assert!(!dgs.is_empty());
        assert_eq!(dgs[0][2], 1, "InitResponse datagram must be encrypted");
        let (_, cmds) = conn.enet.parse_datagram(&dgs[0]).unwrap();
        assert!(cmds.iter().any(|cmd| cmd.seq == enc[0] as u32 + 1));
    }

    #[test]
    fn web_rpc_succeeds_on_master_and_game_servers_with_expected_schema() {
        let mut srv = test_server();
        let master_sock = socket_index(Role::Master, false);
        let game_sock = socket_index(Role::Game, false);
        let name_sock = socket_index(Role::Name, false);

        srv.conns
            .insert(1, dummy_conn(master_sock, 48201, "app", "alice"));
        srv.conns
            .insert(2, dummy_conn(game_sock, 48202, "app", "alice"));
        srv.conns
            .insert(3, dummy_conn(name_sock, 48203, "app", "alice"));

        for (id, uri_param, expected_uri) in [
            (1u64, Some("GetData"), "GetData"),
            (1u64, None, ""),
            (2u64, Some("SaveProgress"), "SaveProgress"),
            (2u64, None, ""),
        ] {
            let mut params = Vec::new();
            if let Some(uri) = uri_param {
                params.push((key::URI_PATH, Value::Str(uri.into())));
            }
            srv.on_op(
                id,
                Request {
                    code: op::WEB_RPC,
                    params,
                },
                0,
                true,
                false,
                0,
            );
            let msgs = decode_msgs(srv.conns.get_mut(&id).unwrap());
            let Some(Msg::Response(r)) = msgs.first() else {
                panic!("expected WebRpc response for id={id}");
            };
            assert_eq!(r.code, op::WEB_RPC);
            assert_eq!(r.ret, err::OK);
            assert_eq!(
                param(&r.params, key::URI_PATH),
                Some(&Value::Str(expected_uri.into()))
            );
            assert_eq!(
                param(&r.params, key::WEB_RPC_RETURN_CODE),
                Some(&Value::Byte(0))
            );
            assert_eq!(
                param(&r.params, key::WEB_RPC_RETURN_MESSAGE),
                Some(&Value::Str(String::new()))
            );
            assert_eq!(
                param(&r.params, key::WEB_RPC_PARAMETERS),
                Some(&Value::Dict(
                    DictTy {
                        key: Ty::Str,
                        val: Ty::Any,
                    },
                    vec![],
                ))
            );
        }

        // Name server does not accept WebRpc.
        srv.on_op(
            3,
            Request {
                code: op::WEB_RPC,
                params: vec![(key::URI_PATH, Value::Str("Nope".into()))],
            },
            0,
            true,
            false,
            0,
        );
        let msgs = decode_msgs(srv.conns.get_mut(&3).unwrap());
        let Some(Msg::Response(r)) = msgs.first() else {
            panic!("expected error response on name server");
        };
        assert_eq!(r.code, op::WEB_RPC);
        assert_eq!(r.ret, err::OPERATION_INVALID);
    }

    #[test]
    fn late_join_skips_nonzero_group_cache_and_voice_event_202_uses_groups() {
        let mut srv = test_server();
        let game_sock = socket_index(Role::Game, false);
        let app = ("voice-app".into(), "1.0".into());
        let gk = (app.clone(), "room".into());
        let mut g = Game::new((app.clone(), String::new(), 0), 0);
        g.created = true;
        g.last_actor = 1;
        let mut a1 = actor(1, "u1", None, false);
        a1.conn = 1;
        a1.groups[0] |= 1u64 << 5;
        g.actors.push(a1);
        srv.games.insert(gk.clone(), g);

        let mut c1 = dummy_conn(game_sock, 45101, "voice-app", "u1");
        c1.game = Some(gk.clone());
        c1.actor = 1;
        srv.conns.insert(1, c1);

        // Cache one event in group 0 and one in group 5.
        srv.on_raise_event(
            1,
            Request {
                code: op::RAISE_EVENT,
                params: vec![(key::CODE, Value::Byte(41)), (key::CACHE, Value::Byte(4))],
            },
            0,
            true,
            0,
        );
        srv.on_raise_event(
            1,
            Request {
                code: op::RAISE_EVENT,
                params: vec![
                    (key::CODE, Value::Byte(42)),
                    (key::CACHE, Value::Byte(4)),
                    (key::GROUP, Value::Byte(5)),
                ],
            },
            0,
            true,
            0,
        );

        // Actor 2 joins late -> should receive cached event 41 (group 0) but NOT 42 (group 5).
        let mut c2 = dummy_conn(game_sock, 45102, "voice-app", "u2");
        c2.game = Some(gk.clone());
        srv.conns.insert(2, c2);
        srv.on_op(
            2,
            Request {
                code: op::JOIN_GAME,
                params: vec![(key::GAME_ID, Value::Str("room".into()))],
            },
            0,
            true,
            false,
            10,
        );
        let join_ev_codes: Vec<u8> = decode_msgs(srv.conns.get_mut(&2).unwrap())
            .into_iter()
            .filter_map(|m| match m {
                Msg::Event(e) => Some(e.code),
                _ => None,
            })
            .collect();
        assert!(join_ev_codes.contains(&41), "group-0 cached event replayed");
        assert!(
            !join_ev_codes.contains(&42),
            "non-zero group cached event must not replay on join"
        );
        let _ = decode_msgs(srv.conns.get_mut(&1).unwrap());

        // Voice event 202 on group 5, channel 1 (unreliable): actor 2 not in group 5 yet -> dropped.
        srv.on_raise_event(
            1,
            Request {
                code: op::RAISE_EVENT,
                params: vec![
                    (key::CODE, Value::Byte(202)),
                    (key::GROUP, Value::Byte(5)),
                    (key::DATA, Value::Bytes(vec![1, 2, 3])),
                ],
            },
            1,
            false,
            20,
        );
        assert!(decode_msgs(srv.conns.get_mut(&2).unwrap()).is_empty());

        // Actor 2 subscribes to group 5 via CHANGE_GROUPS -> receives voice event 202 on channel 1.
        srv.on_op(
            2,
            Request {
                code: op::CHANGE_GROUPS,
                params: vec![(key::ADD, Value::Bytes(vec![5]))],
            },
            0,
            true,
            false,
            30,
        );
        let _ = decode_msgs(srv.conns.get_mut(&2).unwrap());
        srv.on_raise_event(
            1,
            Request {
                code: op::RAISE_EVENT,
                params: vec![
                    (key::CODE, Value::Byte(202)),
                    (key::GROUP, Value::Byte(5)),
                    (key::DATA, Value::Bytes(vec![4, 5, 6])),
                ],
            },
            1,
            false,
            40,
        );
        let voice_msgs = decode_msgs(srv.conns.get_mut(&2).unwrap());
        assert!(
            voice_msgs
                .iter()
                .any(|m| matches!(m, Msg::Event(e) if e.code == 202)),
            "subscribed actor should receive voice event 202"
        );

        // Empty REMOVE array unsubscribes from all non-zero groups.
        srv.on_op(
            2,
            Request {
                code: op::CHANGE_GROUPS,
                params: vec![(key::REMOVE, Value::Bytes(vec![]))],
            },
            0,
            true,
            false,
            50,
        );
        let _ = decode_msgs(srv.conns.get_mut(&2).unwrap());
        srv.on_raise_event(
            1,
            Request {
                code: op::RAISE_EVENT,
                params: vec![
                    (key::CODE, Value::Byte(202)),
                    (key::GROUP, Value::Byte(5)),
                    (key::DATA, Value::Bytes(vec![7, 8, 9])),
                ],
            },
            1,
            false,
            60,
        );
        assert!(decode_msgs(srv.conns.get_mut(&2).unwrap()).is_empty());
    }
}
