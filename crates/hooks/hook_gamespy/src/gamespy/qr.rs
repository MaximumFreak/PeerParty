//! GameSpy Query & Reporting (QR2 binary + QR1 ASCII) and Availability (`UDP 27900`),
//! backed by PeerParty's LAN lobby engine (`gamespy.server`).

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::{Duration, Instant};

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Attr, Event, Lan, Lobby, Member, Permission, Query, Value};
use peerparty_hook_rt::util::baas::SearchHub;

use crate::net::Front;

use super::NS;
use super::crypto::{self, KvBuilder};
use super::gp;

/// Standard GameSpy QR2 / QR1 / Availability UDP port.
pub(crate) const QR_PORT_DEFAULT: u16 = 27900;

/// QR2 server-to-client / response prefix.
pub(crate) const QR2_MAGIC: [u8; 2] = [0xFE, 0xFD];

pub(crate) const QR2_CHALLENGE: u8 = 0x01;
pub(crate) const QR2_ECHO: u8 = 0x02;
pub(crate) const QR2_HEARTBEAT: u8 = 0x03;
pub(crate) const QR2_ECHO_RESPONSE: u8 = 0x05;
pub(crate) const QR2_CLIENT_MESSAGE: u8 = 0x06;
pub(crate) const QR2_CLIENT_MESSAGE_ACK: u8 = 0x07;
pub(crate) const QR2_KEEPALIVE: u8 = 0x08;
pub(crate) const QR2_AVAILABLE: u8 = 0x09;
pub(crate) const QR2_CLIENT_REGISTERED: u8 = 0x0A;

const MAX_LOCAL_SERVERS: usize = 64;
const SERVER_TTL: Duration = Duration::from_secs(120);
const SEARCH_WAIT: Duration = Duration::from_millis(200);
const MAX_PENDING_SEARCHES: usize = 16;
const STALE_SEARCH_AGE: Duration = Duration::from_secs(30);

static QR_PORT: AtomicU16 = AtomicU16::new(QR_PORT_DEFAULT);

/// A registered GameSpy server (local via QR2/QR1 or discovered from a LAN peer).
#[derive(Clone, Debug)]
pub(crate) struct GameServer {
    pub gamename: String,
    pub public_ip: Ipv4Addr,
    pub query_port: u16,
    pub local_ip: Option<Ipv4Addr>,
    pub local_port: Option<u16>,
    pub keys: HashMap<String, String>,
    pub updated: Instant,
    pub lobby_id: Option<String>,
}

impl GameServer {
    /// Looks up a server browser field value (case-insensitively).
    pub(crate) fn field_value(&self, field: &str) -> Option<&str> {
        self.keys
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(field))
            .map(|(_, v)| v.as_str())
    }
}

struct RegistryInner {
    /// Local servers keyed by `(instance_key_u32, src_port)`.
    local: HashMap<(u32, u16), GameServer>,
    /// Earliest expiry instant (`s.updated + SERVER_TTL`) among entries in `local`,
    /// or `None` when `local` is empty.
    next_local_expire: Option<Instant>,
    /// Verified challenge instance keys.
    challenged: HashMap<(u32, u16), Instant>,
    /// Earliest expiry instant (`ts + SERVER_TTL`) among entries in `challenged`,
    /// or `None` when `challenged` is empty.
    next_challenged_expire: Option<Instant>,
}

impl RegistryInner {
    fn new() -> Self {
        Self {
            local: HashMap::new(),
            next_local_expire: None,
            challenged: HashMap::new(),
            next_challenged_expire: None,
        }
    }

    fn note_local_expiry(&mut self, updated: Instant) {
        let exp = updated + SERVER_TTL;
        self.next_local_expire = Some(match self.next_local_expire {
            Some(cur) => cur.min(exp),
            None => exp,
        });
    }

    fn note_challenged_expiry(&mut self, ts: Instant) {
        let exp = ts + SERVER_TTL;
        self.next_challenged_expire = Some(match self.next_challenged_expire {
            Some(cur) => cur.min(exp),
            None => exp,
        });
    }

    fn sweep_local(&mut self, now: Instant) -> Vec<String> {
        if self.next_local_expire.is_none_or(|t| now < t) {
            return Vec::new();
        }
        let mut next: Option<Instant> = None;
        let mut expired_keys = Vec::new();
        let mut evicted_lids = Vec::new();
        self.local.retain(|k, s| {
            let keep = now.duration_since(s.updated) < SERVER_TTL;
            if keep {
                let exp = s.updated + SERVER_TTL;
                next = Some(match next {
                    Some(cur) => cur.min(exp),
                    None => exp,
                });
            } else {
                expired_keys.push(*k);
                if let Some(lid) = s.lobby_id.clone() {
                    evicted_lids.push(lid);
                }
            }
            keep
        });
        self.next_local_expire = next;
        for k in expired_keys {
            self.challenged.remove(&k);
        }
        if self.challenged.is_empty() {
            self.next_challenged_expire = None;
        }
        evicted_lids
    }

    fn sweep_challenged(&mut self, now: Instant) {
        if self.next_challenged_expire.is_none_or(|t| now < t) {
            return;
        }
        let mut next: Option<Instant> = None;
        self.challenged.retain(|_, ts| {
            let keep = now.duration_since(*ts) < SERVER_TTL;
            if keep {
                let exp = *ts + SERVER_TTL;
                next = Some(match next {
                    Some(cur) => cur.min(exp),
                    None => exp,
                });
            }
            keep
        });
        self.next_challenged_expire = next;
    }
}

fn leave_lan_lobbies(ids: Vec<String>) {
    if ids.is_empty() {
        return;
    }
    if let Some(lan) = crate::net::lan_if_started() {
        for lid in ids {
            let _ = lan.leave(&lid);
        }
    }
}

/// Shared GameSpy server registry (local QR2/QR1 + PeerParty LAN discovery).
pub struct ServerRegistry {
    inner: Mutex<RegistryInner>,
}

impl ServerRegistry {
    fn new() -> Self {
        Self {
            inner: Mutex::new("gamespy.qr.registry", RegistryInner::new()),
        }
    }

    /// Upserts a local server from a QR2 or QR1 heartbeat.
    pub(crate) fn upsert_local(
        &self,
        key: (u32, u16),
        gamename: String,
        public_ip: Ipv4Addr,
        query_port: u16,
        keys: HashMap<String, String>,
    ) {
        let now = Instant::now();
        let local_ip = keys
            .get("localip0")
            .and_then(|v| v.parse::<Ipv4Addr>().ok());
        let local_port = keys
            .get("localport")
            .and_then(|v| v.parse::<u16>().ok())
            .or_else(|| keys.get("hostport").and_then(|v| v.parse::<u16>().ok()));
        let lobby_id = format!("gs-{:08x}-{}", key.0, key.1);

        let srv = GameServer {
            gamename: gamename.to_ascii_lowercase(),
            public_ip,
            query_port,
            local_ip,
            local_port,
            keys,
            updated: now,
            lobby_id: Some(lobby_id.clone()),
        };

        let lan_lobby =
            crate::net::lan_if_started().map(|lan| (lan, lobby_from_server(&srv, lan.me())));

        let evicted_lids = {
            let mut inner = self.inner.lock();
            let mut evicted_lids = inner.sweep_local(now);
            if inner.local.len() >= MAX_LOCAL_SERVERS
                && !inner.local.contains_key(&key)
                && let Some(oldest) = inner
                    .local
                    .iter()
                    .min_by_key(|(_, s)| s.updated)
                    .map(|(k, _)| *k)
                && let Some(evicted) = inner.local.remove(&oldest)
            {
                inner.challenged.remove(&oldest);
                if inner.challenged.is_empty() {
                    inner.next_challenged_expire = None;
                }
                if let Some(lid) = evicted.lobby_id {
                    evicted_lids.push(lid);
                }
            }
            inner.local.insert(key, srv);
            inner.note_local_expiry(now);
            evicted_lids
        };
        leave_lan_lobbies(evicted_lids);

        if let Some((lan, lobby)) = lan_lobby {
            if lan.is_owner(&lobby.id) {
                let _ = lan.update(&lobby.id, Some(&lobby), &[], &[]);
            } else {
                let _ = lan.create_lobby(lobby);
            }
        }
    }

    /// Removes a local server (e.g., on `statechanged=2` shutdown heartbeat).
    pub(crate) fn remove_local(&self, key: (u32, u16)) {
        let removed = {
            let mut inner = self.inner.lock();
            inner.challenged.remove(&key);
            if inner.challenged.is_empty() {
                inner.next_challenged_expire = None;
            }
            let out = inner.local.remove(&key);
            if inner.local.is_empty() {
                inner.next_local_expire = None;
            }
            out
        };
        if let Some(srv) = removed
            && let (Some(lan), Some(lid)) = (crate::net::lan_if_started(), srv.lobby_id)
        {
            let _ = lan.leave(&lid);
        }
    }

    /// Refreshes the last-seen timestamp for a local server on `KEEPALIVE`.
    pub(crate) fn touch_local(&self, key: (u32, u16)) {
        let mut inner = self.inner.lock();
        let updated = if let Some(srv) = inner.local.get_mut(&key) {
            let now = Instant::now();
            srv.updated = now;
            Some(now)
        } else {
            None
        };
        if let Some(now) = updated {
            inner.note_local_expiry(now);
        }
    }

    /// Lists all active servers (local + LAN-discovered) matching `gamename` (or all if empty).
    pub(crate) fn list_for_game(&self, gamename: &str) -> Vec<GameServer> {
        let want = gamename.trim().to_ascii_lowercase();
        let now = Instant::now();
        let (mut out, evicted_lids): (Vec<GameServer>, Vec<String>) = {
            let mut inner = self.inner.lock();
            let evicted_lids = inner.sweep_local(now);
            let out = inner
                .local
                .values()
                .filter(|s| want.is_empty() || s.gamename == want)
                .cloned()
                .collect();
            (out, evicted_lids)
        };
        leave_lan_lobbies(evicted_lids);

        if let Some(lan) = crate::net::lan_if_started() {
            for lobby in search_lan_lobbies(lan) {
                if let Some(srv) = server_from_lobby(&lobby) {
                    if !want.is_empty() && srv.gamename != want {
                        continue;
                    }
                    let dup = out
                        .iter()
                        .any(|e| e.public_ip == srv.public_ip && e.query_port == srv.query_port);
                    if !dup {
                        out.push(srv);
                    }
                }
            }
        }
        out
    }

    /// Handles one incoming QR2 (binary) or QR1 (ASCII `\...`) datagram on UDP 27900.
    pub fn handle_datagram(&self, data: &[u8], from: SocketAddr) -> Vec<Vec<u8>> {
        let SocketAddr::V4(from_v4) = from else {
            return Vec::new();
        };
        let Some(&pkt_type) = data.first() else {
            return Vec::new();
        };

        // QR1 ASCII protocol begins with '\'.
        if pkt_type == b'\\' {
            return self.handle_qr1(data, from_v4);
        }

        self.handle_qr2(data, from_v4)
    }

    fn handle_qr1(&self, data: &[u8], from_v4: SocketAddrV4) -> Vec<Vec<u8>> {
        let pairs = crypto::parse_kv_pairs(data);
        let Some(hb_port_str) = crypto::kv_get(&pairs, "heartbeat") else {
            return Vec::new();
        };
        let query_port = hb_port_str.parse::<u16>().unwrap_or(from_v4.port());
        let gamename = crypto::kv_get(&pairs, "gamename")
            .unwrap_or("gamespy")
            .to_string();
        let statechanged = crypto::kv_get(&pairs, "statechanged").unwrap_or("0");
        let key = (0u32, query_port);

        if statechanged == "2" {
            self.remove_local(key);
        } else {
            let mut map = HashMap::new();
            for (k, v) in pairs {
                if !k.eq_ignore_ascii_case("final") {
                    map.insert(k.to_ascii_lowercase(), v);
                }
            }
            self.upsert_local(key, gamename, *from_v4.ip(), query_port, map);
        }

        let mut kv = KvBuilder::new();
        kv.pair("heartbeatresult", "0");
        vec![kv.finish()]
    }

    fn handle_qr2(&self, data: &[u8], from_v4: SocketAddrV4) -> Vec<Vec<u8>> {
        let Some(&pkt_type) = data.first() else {
            return Vec::new();
        };
        match pkt_type {
            // AVAILABLE: [0x09, 0, 0, 0, 0, <gamename>\0] -> [0xFE, 0xFD, 0x09, 0, 0, 0, 0]
            QR2_AVAILABLE => {
                let mut reply = Vec::with_capacity(7);
                reply.extend_from_slice(&QR2_MAGIC);
                reply.push(QR2_AVAILABLE);
                reply.extend_from_slice(&0u32.to_be_bytes()); // 0 = available
                vec![reply]
            }
            // HEARTBEAT: [0x03, instance_key(4), k\0v\0...\0\0]
            QR2_HEARTBEAT => {
                let Some((hdr, rest)) = data.split_first_chunk::<5>() else {
                    return Vec::new();
                };
                let inst = [hdr[1], hdr[2], hdr[3], hdr[4]];
                let inst_u32 = u32::from_be_bytes(inst);
                let keys = parse_qr2_kv(rest);
                let key = (inst_u32, from_v4.port());

                let statechanged = keys.get("statechanged").map(String::as_str).unwrap_or("0");
                if statechanged == "2" {
                    self.remove_local(key);
                    return Vec::new();
                }

                let gamename = keys
                    .get("gamename")
                    .cloned()
                    .unwrap_or_else(|| "gamespy".to_string());
                let query_port = keys
                    .get("hostport")
                    .and_then(|v| v.parse::<u16>().ok())
                    .filter(|&p| p != 0)
                    .unwrap_or(from_v4.port());

                self.upsert_local(key, gamename, *from_v4.ip(), query_port, keys);

                let first_time = {
                    let mut inner = self.inner.lock();
                    let now = Instant::now();
                    inner.sweep_challenged(now);
                    if inner.challenged.len() < MAX_LOCAL_SERVERS {
                        match inner.challenged.entry(key) {
                            std::collections::hash_map::Entry::Occupied(_) => false,
                            std::collections::hash_map::Entry::Vacant(v) => {
                                v.insert(now);
                                inner.note_challenged_expiry(now);
                                true
                            }
                        }
                    } else if inner.challenged.contains_key(&key) {
                        false
                    } else {
                        if let Some(oldest) = inner
                            .challenged
                            .iter()
                            .min_by_key(|(_, ts)| **ts)
                            .map(|(k, _)| *k)
                        {
                            inner.challenged.remove(&oldest);
                        }
                        inner.challenged.insert(key, now);
                        inner.note_challenged_expiry(now);
                        true
                    }
                };

                let mut replies = Vec::with_capacity(2);
                if first_time {
                    // Send QR2 CHALLENGE so servers waiting on a challenge complete registration.
                    let mut chal = Vec::with_capacity(20);
                    chal.extend_from_slice(&QR2_MAGIC);
                    chal.push(QR2_CHALLENGE);
                    chal.extend_from_slice(&inst);
                    chal.extend_from_slice(b"PEERPART\0");
                    replies.push(chal);
                }
                let mut reg = Vec::with_capacity(7);
                reg.extend_from_slice(&QR2_MAGIC);
                reg.push(QR2_CLIENT_REGISTERED);
                reg.extend_from_slice(&inst);
                replies.push(reg);
                replies
            }
            // CHALLENGE response: [0x01, instance_key(4), response\0] -> CLIENT_REGISTERED
            QR2_CHALLENGE => {
                let Some((hdr, _)) = data.split_first_chunk::<5>() else {
                    return Vec::new();
                };
                let inst = [hdr[1], hdr[2], hdr[3], hdr[4]];
                let mut reg = Vec::with_capacity(7);
                reg.extend_from_slice(&QR2_MAGIC);
                reg.push(QR2_CLIENT_REGISTERED);
                reg.extend_from_slice(&inst);
                vec![reg]
            }
            // KEEPALIVE: [0x08, instance_key(4)] -> [0xFE, 0xFD, 0x08, instance_key(4)]
            QR2_KEEPALIVE => {
                let Some((hdr, _)) = data.split_first_chunk::<5>() else {
                    return Vec::new();
                };
                let inst = [hdr[1], hdr[2], hdr[3], hdr[4]];
                self.touch_local((u32::from_be_bytes(inst), from_v4.port()));
                let mut reply = Vec::with_capacity(7);
                reply.extend_from_slice(&QR2_MAGIC);
                reply.push(QR2_KEEPALIVE);
                reply.extend_from_slice(&inst);
                vec![reply]
            }
            // ECHO: [0x02, instance_key(4), payload...] -> [0xFE, 0xFD, 0x05, instance_key(4), payload...]
            QR2_ECHO => {
                let payload_len = data.len().checked_sub(5).map(|n| n.min(256));
                let Some(payload_len) = payload_len else {
                    return Vec::new();
                };
                let Some(body) = data.get(1..5 + payload_len) else {
                    return Vec::new();
                };
                let mut reply = Vec::with_capacity(7 + payload_len);
                reply.extend_from_slice(&QR2_MAGIC);
                reply.push(QR2_ECHO_RESPONSE);
                reply.extend_from_slice(body);
                vec![reply]
            }
            // CLIENT_MESSAGE: [0x06, instance_key(4), msg_key(4), ...] -> CLIENT_MESSAGE_ACK
            QR2_CLIENT_MESSAGE => {
                let Some(body) = data.get(1..9) else {
                    return Vec::new();
                };
                let mut ack = Vec::with_capacity(11);
                ack.extend_from_slice(&QR2_MAGIC);
                ack.push(QR2_CLIENT_MESSAGE_ACK);
                ack.extend_from_slice(body);
                vec![ack]
            }
            _ => Vec::new(),
        }
    }
}

/// Parses NUL-separated `key\0val\0...\0\0` pairs from a QR2 heartbeat payload.
pub fn parse_qr2_kv(bytes: &[u8]) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut parts = bytes.split(|&b| b == 0);
    while let Some(k_bytes) = parts.next() {
        if k_bytes.is_empty() {
            break;
        }
        let Some(v_bytes) = parts.next() else {
            break;
        };
        let k = String::from_utf8_lossy(k_bytes).to_ascii_lowercase();
        let v = String::from_utf8_lossy(v_bytes).into_owned();
        if out.len() < 64 {
            out.insert(k, v);
        }
    }
    out
}

fn lobby_from_server(srv: &GameServer, owner: peerparty_core::PeerId) -> Lobby {
    let max_members = srv
        .keys
        .get("maxplayers")
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(16)
        .clamp(1, 64);
    let mut attrs = vec![
        Attr {
            key: "gamename".into(),
            value: Value::Str(srv.gamename.clone()),
            public: true,
        },
        Attr {
            key: "public_ip".into(),
            value: Value::Str(srv.public_ip.to_string()),
            public: true,
        },
        Attr {
            key: "query_port".into(),
            value: Value::Int(i64::from(srv.query_port)),
            public: true,
        },
    ];
    if let Some(lip) = srv.local_ip {
        attrs.push(Attr {
            key: "local_ip".into(),
            value: Value::Str(lip.to_string()),
            public: true,
        });
    }
    if let Some(lp) = srv.local_port {
        attrs.push(Attr {
            key: "local_port".into(),
            value: Value::Int(i64::from(lp)),
            public: true,
        });
    }
    for (k, v) in srv.keys.iter().take(24) {
        attrs.push(Attr {
            key: format!("k_{k}"),
            value: Value::Str(v.clone()),
            public: true,
        });
    }
    Lobby {
        id: srv
            .lobby_id
            .clone()
            .unwrap_or_else(|| format!("gs-{}", srv.query_port)),
        namespace: NS.into(),
        owner,
        bucket: srv.gamename.clone(),
        max_members,
        permission: Permission::Public,
        allow_invites: true,
        host_migration: false,
        join_by_id: true,
        attrs,
        members: vec![Member {
            id: owner,
            attrs: Vec::new(),
        }],
        claim: Default::default(),
    }
}

fn server_from_lobby(lobby: &Lobby) -> Option<GameServer> {
    let mut gamename = String::new();
    let mut public_ip: Option<Ipv4Addr> = None;
    let mut query_port: u16 = 0;
    let mut local_ip: Option<Ipv4Addr> = None;
    let mut local_port: Option<u16> = None;
    let mut keys = HashMap::new();

    for attr in &lobby.attrs {
        match (attr.key.as_str(), &attr.value) {
            ("gamename", Value::Str(s)) => gamename = s.to_ascii_lowercase(),
            ("public_ip", Value::Str(s)) => public_ip = s.parse().ok(),
            ("query_port", Value::Int(n)) => query_port = u16::try_from(*n).unwrap_or(0),
            ("local_ip", Value::Str(s)) => local_ip = s.parse().ok(),
            ("local_port", Value::Int(n)) => local_port = u16::try_from(*n).ok(),
            (k, Value::Str(s)) => {
                if let Some(rest) = k.strip_prefix("k_") {
                    keys.insert(rest.to_string(), s.clone());
                }
            }
            _ => {}
        }
    }

    let public_ip = public_ip?;
    if query_port == 0 {
        return None;
    }
    Some(GameServer {
        gamename,
        public_ip,
        query_port,
        local_ip,
        local_port,
        keys,
        updated: Instant::now(),
        lobby_id: Some(lobby.id.clone()),
    })
}

fn searches() -> &'static SearchHub {
    static SEARCHES: OnceLock<SearchHub> = OnceLock::new();
    SEARCHES.get_or_init(|| {
        SearchHub::with_limits(
            "gamespy.qr.searches",
            MAX_PENDING_SEARCHES,
            MAX_PENDING_SEARCHES,
            STALE_SEARCH_AGE,
        )
    })
}

fn search_lan_lobbies(lan: &Lan) -> Vec<Lobby> {
    let search_id = lan.search(Query::new(NS));
    searches()
        .wait_timeout(search_id, SEARCH_WAIT)
        .unwrap_or_else(|| lan.my_lobbies(NS))
}

/// Returns the global GameSpy `ServerRegistry`.
pub fn registry() -> &'static ServerRegistry {
    static REG: OnceLock<ServerRegistry> = OnceLock::new();
    REG.get_or_init(ServerRegistry::new)
}

/// Starts the local GameSpy QR2/QR1/Availability UDP server on `ip:27900`.
pub(crate) fn ensure_udp_server(ip: Ipv4Addr) -> Option<u16> {
    static STARTED: OnceLock<Option<u16>> = OnceLock::new();
    *STARTED.get_or_init(|| {
        let sock = UdpSocket::bind(SocketAddrV4::new(ip, QR_PORT_DEFAULT))
            .or_else(|_| UdpSocket::bind(SocketAddrV4::new(ip, 0)))
            .ok()?;
        let port = sock.local_addr().ok()?.port();
        let _ = sock.set_read_timeout(Some(Duration::from_millis(250)));
        let spawned = std::thread::Builder::new()
            .name("peerparty-gamespy-qr".into())
            .spawn(move || {
                let mut buf = [0u8; 4096];
                loop {
                    match sock.recv_from(&mut buf) {
                        Ok((n, peer)) => {
                            if let Some(pkt) = buf.get(..n) {
                                for reply in registry().handle_datagram(pkt, peer) {
                                    let _ = sock.send_to(&reply, peer);
                                }
                            }
                        }
                        Err(e)
                            if matches!(
                                e.kind(),
                                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                            ) => {}
                        Err(_) => std::thread::sleep(Duration::from_millis(50)),
                    }
                }
            });
        match spawned {
            Ok(_) => {
                QR_PORT.store(port, Ordering::Relaxed);
                peerparty_core::own::udp(port).forever();
                crate::log!("gamespy qr2/qr1 udp on {ip}:{port}");
                Some(port)
            }
            Err(e) => {
                crate::log!("gamespy qr spawn failed: {e}");
                None
            }
        }
    })
}

/// Starts the background LAN event pump for `Front::GameSpy`.
pub(crate) fn ensure_pump() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        crate::net::subscribe(Front::GameSpy);
        let builder = std::thread::Builder::new().name("peerparty-gamespy-pump".into());
        if let Err(e) = builder.spawn(pump_loop) {
            crate::log!("gamespy lan pump spawn failed: {e}");
        }
    });
}

pub(crate) fn should_accept_chan(socket: &str) -> bool {
    socket == super::BUDDY_SOCK
}

pub(crate) fn handle_lan_event(lan: Option<&Lan>, ev: Event) {
    match ev {
        Event::SearchDone { search, results } => {
            searches().complete(search, results);
        }
        Event::PeerJoined(peer) => {
            let name = lan
                .and_then(|l| {
                    l.peers()
                        .into_iter()
                        .find(|(id, _)| *id == peer)
                        .map(|(_, name)| name)
                })
                .unwrap_or_default();
            gp::note_lan_peer(peer, &name);
        }
        Event::ChanRequest { peer, socket } if should_accept_chan(&socket) => {
            if let Some(l) = lan {
                l.accept(peer, &socket);
            }
        }
        _ => {}
    }
}

fn pump_loop() {
    let mut pkts = Vec::new();
    loop {
        let lan = crate::net::lan_if_started();
        for ev in crate::net::take(Front::GameSpy) {
            handle_lan_event(lan, ev);
        }
        if let Some(l) = lan {
            pkts.clear();
            l.receive_batch_where(None, 32, should_accept_chan, &mut pkts);
            for pkt in pkts.drain(..) {
                gp::deliver_buddy_message(pkt.peer, &pkt.data);
            }
        }
        crate::net::wait_events(Front::GameSpy, Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_server(updated: Instant, port: u16) -> GameServer {
        GameServer {
            gamename: "testgame".into(),
            public_ip: Ipv4Addr::LOCALHOST,
            query_port: port,
            local_ip: None,
            local_port: None,
            keys: HashMap::new(),
            updated,
            lobby_id: None,
        }
    }

    #[test]
    fn sweep_local_empty_map_is_noop() {
        let mut inner = RegistryInner::new();
        assert!(inner.next_local_expire.is_none());
        inner.sweep_local(Instant::now() + SERVER_TTL);
        assert!(inner.local.is_empty());
        assert!(inner.next_local_expire.is_none());
    }

    #[test]
    fn sweep_local_skips_retain_before_cached_deadline() {
        let mut inner = RegistryInner::new();
        let t0 = Instant::now();
        // Insert an entry directly with an earlier timestamp than the cached deadline
        // to prove sweep_local obeys the fast-path gate when now < next_local_expire.
        inner.local.insert((1, 7777), sample_server(t0, 7777));
        inner.next_local_expire = Some(t0 + SERVER_TTL + Duration::from_secs(10));

        inner.sweep_local(t0 + SERVER_TTL);
        assert!(inner.local.contains_key(&(1, 7777)));
        assert_eq!(
            inner.next_local_expire,
            Some(t0 + SERVER_TTL + Duration::from_secs(10))
        );
    }

    #[test]
    fn sweep_local_exact_boundary_expiry_evicts_server() {
        let mut inner = RegistryInner::new();
        let t0 = Instant::now();
        inner.local.insert((1, 1000), sample_server(t0, 1000));
        inner.note_local_expiry(t0);
        assert_eq!(inner.next_local_expire, Some(t0 + SERVER_TTL));

        // 1 ns before expiry: kept.
        inner.sweep_local(t0 + SERVER_TTL - Duration::from_nanos(1));
        assert!(inner.local.contains_key(&(1, 1000)));
        assert_eq!(inner.next_local_expire, Some(t0 + SERVER_TTL));

        // Exact boundary (now == updated + SERVER_TTL): evicted and deadline cleared.
        inner.sweep_local(t0 + SERVER_TTL);
        assert!(inner.local.is_empty());
        assert!(inner.next_local_expire.is_none());
    }

    #[test]
    fn sweep_local_partial_expiry_advances_next_local_expire() {
        let mut inner = RegistryInner::new();
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_secs(10);
        let t2 = t0 + Duration::from_secs(30);

        for (key, updated) in [((1, 1), t0), ((2, 2), t1), ((3, 3), t2)] {
            inner.local.insert(key, sample_server(updated, key.1));
            inner.note_local_expiry(updated);
        }
        assert_eq!(inner.next_local_expire, Some(t0 + SERVER_TTL));

        inner.sweep_local(t0 + SERVER_TTL);
        assert_eq!(inner.local.len(), 2);
        assert!(!inner.local.contains_key(&(1, 1)));
        assert_eq!(inner.next_local_expire, Some(t1 + SERVER_TTL));

        inner.sweep_local(t1 + SERVER_TTL);
        assert_eq!(inner.local.len(), 1);
        assert!(!inner.local.contains_key(&(2, 2)));
        assert_eq!(inner.next_local_expire, Some(t2 + SERVER_TTL));

        inner.sweep_local(t2 + SERVER_TTL);
        assert!(inner.local.is_empty());
        assert!(inner.next_local_expire.is_none());
    }

    #[test]
    fn sweep_local_refresh_before_expiry_keeps_server_and_advances_deadline() {
        let mut inner = RegistryInner::new();
        let t0 = Instant::now();
        let key = (7, 27015);
        inner.local.insert(key, sample_server(t0, 27015));
        inner.note_local_expiry(t0);

        let refreshed = t0 + Duration::from_secs(60);
        if let Some(srv) = inner.local.get_mut(&key) {
            srv.updated = refreshed;
        }
        inner.note_local_expiry(refreshed);
        // Conservative min stays at t0 + SERVER_TTL until the first sweep.
        assert_eq!(inner.next_local_expire, Some(t0 + SERVER_TTL));

        // Sweeping at the old deadline keeps the refreshed entry and advances next_local_expire.
        inner.sweep_local(t0 + SERVER_TTL);
        assert!(inner.local.contains_key(&key));
        assert_eq!(inner.next_local_expire, Some(refreshed + SERVER_TTL));

        // Sweeping at the new deadline evicts it.
        inner.sweep_local(refreshed + SERVER_TTL);
        assert!(inner.local.is_empty());
        assert!(inner.next_local_expire.is_none());
    }

    #[test]
    fn remove_local_clears_next_local_expire_when_last_removed() {
        let reg = ServerRegistry::new();
        let key = (42, 27900);
        let now = Instant::now();
        {
            let mut inner = reg.inner.lock();
            inner.local.insert(key, sample_server(now, 27900));
            inner.note_local_expiry(now);
            assert!(inner.next_local_expire.is_some());
        }
        reg.remove_local(key);
        let inner = reg.inner.lock();
        assert!(inner.local.is_empty());
        assert!(inner.next_local_expire.is_none());
    }

    #[test]
    fn sweep_challenged_empty_fast_path_boundary_partial_refresh_and_remove() {
        let mut inner = RegistryInner::new();
        let t0 = Instant::now();

        // Empty map is a no-op.
        assert!(inner.next_challenged_expire.is_none());
        inner.sweep_challenged(t0 + SERVER_TTL);
        assert!(inner.challenged.is_empty());
        assert!(inner.next_challenged_expire.is_none());

        // Fast-path skips retain while now < next_challenged_expire.
        inner.challenged.insert((1, 7000), t0);
        inner.next_challenged_expire = Some(t0 + SERVER_TTL + Duration::from_secs(10));
        inner.sweep_challenged(t0 + SERVER_TTL);
        assert!(inner.challenged.contains_key(&(1, 7000)));
        assert_eq!(
            inner.next_challenged_expire,
            Some(t0 + SERVER_TTL + Duration::from_secs(10))
        );

        // Exact boundary expiry evicts and clears next_challenged_expire.
        inner.next_challenged_expire = None;
        inner.note_challenged_expiry(t0);
        inner.sweep_challenged(t0 + SERVER_TTL - Duration::from_nanos(1));
        assert!(inner.challenged.contains_key(&(1, 7000)));
        inner.sweep_challenged(t0 + SERVER_TTL);
        assert!(inner.challenged.is_empty());
        assert!(inner.next_challenged_expire.is_none());

        // Partial expiry advances next_challenged_expire to the earliest remaining entry.
        let t1 = t0 + Duration::from_secs(15);
        let t2 = t0 + Duration::from_secs(40);
        for (key, ts) in [((1, 1), t0), ((2, 2), t1), ((3, 3), t2)] {
            inner.challenged.insert(key, ts);
            inner.note_challenged_expiry(ts);
        }
        assert_eq!(inner.next_challenged_expire, Some(t0 + SERVER_TTL));
        inner.sweep_challenged(t0 + SERVER_TTL);
        assert_eq!(inner.challenged.len(), 2);
        assert!(!inner.challenged.contains_key(&(1, 1)));
        assert_eq!(inner.next_challenged_expire, Some(t1 + SERVER_TTL));

        // Refresh before expiry keeps the entry across the old deadline and advances.
        let refreshed = t0 + Duration::from_secs(60);
        inner.challenged.insert((2, 2), refreshed);
        inner.note_challenged_expiry(refreshed);
        assert_eq!(inner.next_challenged_expire, Some(t1 + SERVER_TTL));
        inner.sweep_challenged(t1 + SERVER_TTL);
        assert!(inner.challenged.contains_key(&(2, 2)));
        assert!(inner.challenged.contains_key(&(3, 3)));
        assert_eq!(inner.next_challenged_expire, Some(t2 + SERVER_TTL));
        inner.sweep_challenged(t2 + SERVER_TTL);
        assert_eq!(inner.challenged.len(), 1);
        assert_eq!(inner.next_challenged_expire, Some(refreshed + SERVER_TTL));
        inner.sweep_challenged(refreshed + SERVER_TTL);
        assert!(inner.challenged.is_empty());
        assert!(inner.next_challenged_expire.is_none());

        // remove_local clears next_challenged_expire when removing the last entry.
        let reg = ServerRegistry::new();
        let key = (9, 27901);
        {
            let mut g = reg.inner.lock();
            g.challenged.insert(key, t0);
            g.note_challenged_expiry(t0);
            assert!(g.next_challenged_expire.is_some());
        }
        reg.remove_local(key);
        let g = reg.inner.lock();
        assert!(g.challenged.is_empty());
        assert!(g.next_challenged_expire.is_none());
    }

    #[test]
    fn sweep_local_returns_evicted_lobby_id_and_clears_challenged() {
        let mut inner = RegistryInner::new();
        let t0 = Instant::now();
        let key = (55, 27902);
        let mut srv = sample_server(t0, 27902);
        srv.lobby_id = Some("gs-00000037-27902".into());
        inner.local.insert(key, srv);
        inner.note_local_expiry(t0);
        inner.challenged.insert(key, t0);
        inner.note_challenged_expiry(t0);

        let evicted = inner.sweep_local(t0 + SERVER_TTL);
        assert_eq!(evicted, vec!["gs-00000037-27902".to_string()]);
        assert!(inner.local.is_empty());
        assert!(inner.challenged.is_empty());
        assert!(inner.next_challenged_expire.is_none());
    }
}
