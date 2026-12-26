//! GameSpy Query & Reporting (QR2 binary + QR1 ASCII) and Availability (`UDP 27900`),
//! backed by PeerParty's LAN lobby engine (`gamespy.server`).

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::{Duration, Instant};

use peerparty_core::sync::{Condvar, traced::Mutex};
use peerparty_core::{Attr, Event, Lan, Lobby, Member, Permission, Query, Value};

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
        let lower = field.to_ascii_lowercase();
        self.keys
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&lower))
            .map(|(_, v)| v.as_str())
    }
}

struct RegistryInner {
    /// Local servers keyed by `(instance_key_u32, src_port)`.
    local: HashMap<(u32, u16), GameServer>,
    /// Verified challenge instance keys.
    challenged: HashMap<(u32, u16), Instant>,
    /// Pending LAN search results populated by `pump_loop`.
    search_results: HashMap<u64, (Instant, Vec<Lobby>)>,
}

impl RegistryInner {
    fn new() -> Self {
        Self {
            local: HashMap::new(),
            challenged: HashMap::new(),
            search_results: HashMap::new(),
        }
    }
}

/// Shared GameSpy server registry (local QR2/QR1 + PeerParty LAN discovery).
pub struct ServerRegistry {
    inner: Mutex<RegistryInner>,
    search_cv: Condvar,
}

impl ServerRegistry {
    fn new() -> Self {
        Self {
            inner: Mutex::new("gamespy.qr.registry", RegistryInner::new()),
            search_cv: Condvar::new(),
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

        {
            let mut inner = self.inner.lock();
            inner
                .local
                .retain(|_, s| now.duration_since(s.updated) < SERVER_TTL);
            if inner.local.len() >= MAX_LOCAL_SERVERS
                && !inner.local.contains_key(&key)
                && let Some(oldest) = inner
                    .local
                    .iter()
                    .min_by_key(|(_, s)| s.updated)
                    .map(|(k, _)| *k)
            {
                inner.local.remove(&oldest);
            }
            inner.local.insert(key, srv.clone());
        }

        if let Some(lan) = crate::net::lan_if_started() {
            let lobby = lobby_from_server(&srv, lan.me());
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
            inner.local.remove(&key)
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
        if let Some(srv) = inner.local.get_mut(&key) {
            srv.updated = Instant::now();
        }
    }

    /// Lists all active servers (local + LAN-discovered) matching `gamename` (or all if empty).
    pub(crate) fn list_for_game(&self, gamename: &str) -> Vec<GameServer> {
        let want = gamename.trim().to_ascii_lowercase();
        let now = Instant::now();
        let mut out: Vec<GameServer> = {
            let mut inner = self.inner.lock();
            inner
                .local
                .retain(|_, s| now.duration_since(s.updated) < SERVER_TTL);
            inner
                .local
                .values()
                .filter(|s| want.is_empty() || s.gamename == want)
                .cloned()
                .collect()
        };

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
        if data.is_empty() {
            return Vec::new();
        }

        // QR1 ASCII protocol begins with '\'.
        if data[0] == b'\\' {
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
        let pkt_type = data[0];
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
                if data.len() < 5 {
                    return Vec::new();
                }
                let inst = [data[1], data[2], data[3], data[4]];
                let inst_u32 = u32::from_be_bytes(inst);
                let keys = parse_qr2_kv(&data[5..]);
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
                    inner
                        .challenged
                        .retain(|_, ts| now.duration_since(*ts) < SERVER_TTL);
                    let is_new = !inner.challenged.contains_key(&key);
                    if is_new {
                        if inner.challenged.len() >= MAX_LOCAL_SERVERS
                            && let Some(oldest) = inner
                                .challenged
                                .iter()
                                .min_by_key(|(_, ts)| **ts)
                                .map(|(k, _)| *k)
                        {
                            inner.challenged.remove(&oldest);
                        }
                        inner.challenged.insert(key, now);
                    }
                    is_new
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
                if data.len() < 5 {
                    return Vec::new();
                }
                let inst = [data[1], data[2], data[3], data[4]];
                let mut reg = Vec::with_capacity(7);
                reg.extend_from_slice(&QR2_MAGIC);
                reg.push(QR2_CLIENT_REGISTERED);
                reg.extend_from_slice(&inst);
                vec![reg]
            }
            // KEEPALIVE: [0x08, instance_key(4)] -> [0xFE, 0xFD, 0x08, instance_key(4)]
            QR2_KEEPALIVE => {
                if data.len() < 5 {
                    return Vec::new();
                }
                let inst = [data[1], data[2], data[3], data[4]];
                self.touch_local((u32::from_be_bytes(inst), from_v4.port()));
                let mut reply = Vec::with_capacity(7);
                reply.extend_from_slice(&QR2_MAGIC);
                reply.push(QR2_KEEPALIVE);
                reply.extend_from_slice(&inst);
                vec![reply]
            }
            // ECHO: [0x02, instance_key(4), payload...] -> [0xFE, 0xFD, 0x05, instance_key(4), payload...]
            QR2_ECHO => {
                if data.len() < 5 {
                    return Vec::new();
                }
                let payload_len = (data.len() - 5).min(256);
                let mut reply = Vec::with_capacity(7 + payload_len);
                reply.extend_from_slice(&QR2_MAGIC);
                reply.push(QR2_ECHO_RESPONSE);
                reply.extend_from_slice(&data[1..5 + payload_len]);
                vec![reply]
            }
            // CLIENT_MESSAGE: [0x06, instance_key(4), msg_key(4), ...] -> CLIENT_MESSAGE_ACK
            QR2_CLIENT_MESSAGE => {
                if data.len() < 9 {
                    return Vec::new();
                }
                let mut ack = Vec::with_capacity(11);
                ack.extend_from_slice(&QR2_MAGIC);
                ack.push(QR2_CLIENT_MESSAGE_ACK);
                ack.extend_from_slice(&data[1..9]);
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
            (k, Value::Str(s)) if k.starts_with("k_") => {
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

fn search_lan_lobbies(lan: &Lan) -> Vec<Lobby> {
    let search_id = lan.search(Query::new(NS));
    let reg = registry();
    let deadline = Instant::now() + SEARCH_WAIT;
    let mut inner = reg.inner.lock();
    loop {
        if let Some((_, found)) = inner.search_results.remove(&search_id) {
            return found;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            drop(inner);
            return lan.my_lobbies(NS);
        }
        inner = inner.wait_timeout(&reg.search_cv, left);
    }
}

/// Returns the global GameSpy `ServerRegistry`.
pub fn registry() -> &'static ServerRegistry {
    static REG: OnceLock<ServerRegistry> = OnceLock::new();
    REG.get_or_init(ServerRegistry::new)
}

/// Returns the bound QR2/QR1 UDP port.
#[cfg(test)]
#[expect(dead_code, reason = "test-only port helper")]
pub(crate) fn qr_port() -> u16 {
    QR_PORT.load(Ordering::Relaxed)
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
                            for reply in registry().handle_datagram(&buf[..n], peer) {
                                let _ = sock.send_to(&reply, peer);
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

fn pump_loop() {
    loop {
        for ev in crate::net::take(Front::GameSpy) {
            match ev {
                Event::SearchDone { search, results } => {
                    let now = Instant::now();
                    let reg = registry();
                    let mut inner = reg.inner.lock();
                    inner
                        .search_results
                        .retain(|_, (ts, _)| now.saturating_duration_since(*ts) < STALE_SEARCH_AGE);
                    if inner.search_results.len() < MAX_PENDING_SEARCHES {
                        inner.search_results.insert(search, (now, results));
                        reg.search_cv.notify_all();
                    }
                }
                Event::PeerJoined(peer) => {
                    let name = crate::net::lan_if_started()
                        .and_then(|lan| {
                            lan.peers()
                                .into_iter()
                                .find(|(id, _)| *id == peer)
                                .map(|(_, name)| name)
                        })
                        .unwrap_or_default();
                    gp::note_lan_peer(peer, &name);
                }
                _ => {}
            }
        }
        crate::net::wait_events(Front::GameSpy, Duration::from_millis(50));
    }
}
