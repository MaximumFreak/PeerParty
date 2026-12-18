//! Quazal / Rendez-Vous UDP Auth & Secure servers and RMC protocol dispatch.
//!
//! Bridges Quazal `GameSession` / `MatchMaking` protocols (`0x6E`, `0x6D`, `0x77`)
//! onto PeerParty's LAN engine (`ubisoft.session`) while handling `TicketGranting`
//! (`0x0A`), `SecureConnection` (`0x0B`), `NATTraversal` (`0x03`), `Privileges`
//! (`0x73`, basic online multiplayer only), and `UbiAccountManagement` (`0x76`).

use std::collections::{HashMap, VecDeque};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU16, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use crate::net::Front;
use peerparty_core::sync::traced::Mutex;
use peerparty_core::{
    Attr, Event, Lan, Lobby, Member, MemberStatus, PeerId, Permission, Query, Value,
};

use super::NS;
use super::prudp::{
    self, DEFAULT_RC4_KEY, FLAG_ACK, PrudpPacket, PrudpVersion, Rc4, TYPE_CONNECT, TYPE_DATA,
    TYPE_DISCONNECT, TYPE_PING, TYPE_SYN,
};
use super::rmc::{
    self, DdlReader, DdlWriter, ERR_MISSING_DATA, ERR_UNIMPLEMENTED, RESULT_OK, RmcRequest,
};

/// Default Quazal Auth UDP port (falls back to ephemeral if occupied).
pub const AUTH_PORT_DEFAULT: u16 = 21035;
/// Default Quazal Secure UDP port (falls back to ephemeral if occupied).
pub const SECURE_PORT_DEFAULT: u16 = 21036;

/// Quazal RMC protocol IDs.
pub const PROTO_NAT_TRAVERSAL: u16 = 0x03;
pub const PROTO_TICKET_GRANTING: u16 = 0x0A;
pub const PROTO_SECURE_CONNECTION: u16 = 0x0B;
pub const PROTO_MATCHMAKING: u16 = 0x6D;
pub const PROTO_GAME_SESSION: u16 = 0x6E;
pub const PROTO_PRIVILEGES: u16 = 0x73;
pub const PROTO_UBI_ACCOUNT: u16 = 0x76;
pub const PROTO_GAME_SESSION_EX: u16 = 0x77;

const MAX_PEERS: usize = 256;
const MAX_SESSIONS: usize = 128;
const MAX_PENDING_SEARCHES: usize = 32;
const SEARCH_WAIT: Duration = Duration::from_millis(250);
const STALE_SEARCH_AGE: Duration = Duration::from_secs(30);

static AUTH_UDP_PORT: AtomicU16 = AtomicU16::new(AUTH_PORT_DEFAULT);
static SECURE_UDP_PORT: AtomicU16 = AtomicU16::new(SECURE_PORT_DEFAULT);
static NEXT_SESSION_ID: AtomicU32 = AtomicU32::new(1000);
static NEXT_CONN_ID: AtomicU32 = AtomicU32::new(1);

/// Returns the bound Quazal Auth UDP port (or default before start).
pub fn auth_port() -> u16 {
    AUTH_UDP_PORT.load(Ordering::Relaxed)
}

/// Returns the bound Quazal Secure UDP port (or default before start).
#[cfg(test)]
pub fn secure_port() -> u16 {
    SECURE_UDP_PORT.load(Ordering::Relaxed)
}

/// Derives a stable 32-bit Quazal PID from a PeerParty `PeerId`.
pub fn pid_from_peer(peer: PeerId) -> u32 {
    let raw = u32::from_le_bytes([peer.0[0], peer.0[1], peer.0[2], peer.0[3]]);
    (raw & 0x7FFF_FFFF).max(1000)
}

/// Derives a deterministic UUID string from a PeerParty `PeerId`.
pub fn uuid_from_peer(peer: PeerId) -> String {
    let b = peer.0;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0],
        b[1],
        b[2],
        b[3],
        b[4],
        b[5],
        (b[6] & 0x0F) | 0x40,
        b[7],
        (b[8] & 0x3F) | 0x80,
        b[9],
        b[10],
        b[11],
        b[12],
        b[13],
        b[14],
        b[15]
    )
}

/// Returns the local player's stable Quazal PID.
pub fn local_pid() -> u32 {
    crate::net::lan_if_started()
        .map(|lan| pid_from_peer(lan.me()))
        .unwrap_or(1001)
}

/// Returns the local player's display name.
pub fn local_player_name() -> String {
    crate::net::lan_if_started()
        .map(|lan| lan.name().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Player".to_string())
}

/// Returns the local player's deterministic Ubisoft profile UUID.
pub fn local_profile_uuid() -> String {
    crate::net::lan_if_started()
        .map(|lan| uuid_from_peer(lan.me()))
        .unwrap_or_else(|| "00000000-0000-4000-8000-000000000001".to_string())
}

/// A Quazal / Storm multiplayer session tracked locally and mirrored to PeerParty LAN.
#[derive(Clone, Debug)]
pub struct SessionRecord {
    pub session_id: u32,
    pub type_id: u32,
    pub host_pid: u32,
    pub host_url: String,
    pub name: String,
    pub max_players: u32,
    pub participants: Vec<u32>,
    pub lobby_id: Option<String>,
    pub attrs: HashMap<String, String>,
}

struct SessionStore {
    sessions: HashMap<u32, SessionRecord>,
    order: VecDeque<u32>,
    registered_urls: HashMap<u32, String>,
    url_order: VecDeque<u32>,
    search_results: HashMap<u64, (Instant, Vec<Lobby>)>,
}

impl SessionStore {
    fn new() -> Self {
        Self {
            sessions: HashMap::new(),
            order: VecDeque::new(),
            registered_urls: HashMap::new(),
            url_order: VecDeque::new(),
            search_results: HashMap::new(),
        }
    }

    fn upsert_session(&mut self, rec: SessionRecord) {
        let id = rec.session_id;
        if !self.sessions.contains_key(&id) {
            while self.sessions.len() >= MAX_SESSIONS {
                if let Some(old) = self.order.pop_front() {
                    self.sessions.remove(&old);
                } else {
                    break;
                }
            }
            self.order.push_back(id);
        }
        self.sessions.insert(id, rec);
    }

    fn register_url(&mut self, pid: u32, url: String) {
        if !self.registered_urls.contains_key(&pid) {
            while self.registered_urls.len() >= MAX_PEERS {
                if let Some(old) = self.url_order.pop_front() {
                    self.registered_urls.remove(&old);
                } else {
                    break;
                }
            }
            self.url_order.push_back(pid);
        }
        self.registered_urls.insert(pid, url);
    }
}

fn store() -> &'static Mutex<SessionStore> {
    static STORE: OnceLock<Mutex<SessionStore>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new("ubisoft.sessions", SessionStore::new()))
}

fn lobby_id_from_session(session_id: u32) -> String {
    format!("ubi-{session_id}")
}

fn lobby_from_session(rec: &SessionRecord, owner: PeerId) -> Lobby {
    let mut attrs = vec![
        Attr {
            key: "session_id".into(),
            value: Value::Int(i64::from(rec.session_id)),
            public: true,
        },
        Attr {
            key: "type_id".into(),
            value: Value::Int(i64::from(rec.type_id)),
            public: true,
        },
        Attr {
            key: "host_pid".into(),
            value: Value::Int(i64::from(rec.host_pid)),
            public: true,
        },
        Attr {
            key: "host_url".into(),
            value: Value::Str(rec.host_url.clone()),
            public: true,
        },
        Attr {
            key: "name".into(),
            value: Value::Str(rec.name.clone()),
            public: true,
        },
    ];
    for (k, v) in rec.attrs.iter().take(16) {
        attrs.push(Attr {
            key: format!("a_{k}"),
            value: Value::Str(v.clone()),
            public: true,
        });
    }
    Lobby {
        id: rec
            .lobby_id
            .clone()
            .unwrap_or_else(|| lobby_id_from_session(rec.session_id)),
        namespace: NS.into(),
        owner,
        bucket: String::new(),
        max_members: rec.max_players.clamp(1, 64),
        permission: Permission::Public,
        allow_invites: true,
        host_migration: true,
        join_by_id: true,
        attrs,
        members: vec![Member {
            id: owner,
            attrs: Vec::new(),
        }],
        claim: Default::default(),
    }
}

fn search_lan_lobbies(lan: &Lan) -> Vec<Lobby> {
    let search_id = lan.search(Query::new(NS));
    let deadline = Instant::now() + SEARCH_WAIT;
    while Instant::now() < deadline {
        if let Some((_, found)) = store().lock().search_results.remove(&search_id) {
            return found;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    lan.my_lobbies(NS)
}

/// Creates a session (shared between Quazal RMC and Storm REST).
pub fn create_session(
    type_id: u32,
    name: String,
    max_players: u32,
    host_url: String,
    attrs: HashMap<String, String>,
) -> SessionRecord {
    let session_id = NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed);
    let host_pid = local_pid();
    let capped_max = max_players.clamp(1, 64);
    let lobby_id = lobby_id_from_session(session_id);

    let rec = SessionRecord {
        session_id,
        type_id,
        host_pid,
        host_url,
        name,
        max_players: capped_max,
        participants: vec![host_pid],
        lobby_id: Some(lobby_id),
        attrs,
    };

    if let Some(lan) = crate::net::lan_if_started() {
        let lobby = lobby_from_session(&rec, lan.me());
        let _ = lan.create_lobby(lobby);
    }

    store().lock().upsert_session(rec.clone());
    rec
}

/// Updates an existing session's name/attributes.
pub fn update_session(
    session_id: u32,
    name: Option<String>,
    attrs: HashMap<String, String>,
) -> Option<SessionRecord> {
    let mut s = store().lock();
    let rec = s.sessions.get_mut(&session_id)?;
    if let Some(n) = name
        && !n.is_empty()
    {
        rec.name = n;
    }
    for (k, v) in attrs.into_iter().take(16) {
        if rec.attrs.len() < 32 || rec.attrs.contains_key(&k) {
            rec.attrs.insert(k, v);
        }
    }
    let updated = rec.clone();
    drop(s);

    if let (Some(lan), Some(lid)) = (crate::net::lan_if_started(), updated.lobby_id.as_deref()) {
        let edited = lobby_from_session(&updated, lan.me());
        let _ = lan.update(lid, Some(&edited), &[], &[]);
    }
    Some(updated)
}

/// Joins an existing session by ID.
pub fn join_session(session_id: u32, pid: u32) -> Option<SessionRecord> {
    let mut s = store().lock();
    if let Some(rec) = s.sessions.get_mut(&session_id) {
        if !rec.participants.contains(&pid) && (rec.participants.len() as u32) < rec.max_players {
            rec.participants.push(pid);
        }
        return Some(rec.clone());
    }
    drop(s);

    let lan = crate::net::lan_if_started()?;
    let target = search_lan_lobbies(lan).into_iter().find(|l| {
        attr_i64(&l.attrs, "session_id")
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or_else(|| pid_from_peer(l.owner))
            == session_id
    })?;
    if target.owner != lan.me() {
        let _ = lan.join(&target);
    }
    let mut rec = session_from_lobby(&target);
    if !rec.participants.contains(&pid) && (rec.participants.len() as u32) < rec.max_players {
        rec.participants.push(pid);
    }
    store().lock().upsert_session(rec.clone());
    Some(rec)
}

/// Leaves or deletes a session by ID.
pub fn leave_session(session_id: u32, pid: u32, delete: bool) -> bool {
    let mut s = store().lock();
    let Some(rec) = s.sessions.get_mut(&session_id) else {
        return false;
    };
    rec.participants.retain(|&p| p != pid);
    let is_local = pid == local_pid();
    let remove = delete || is_local || rec.participants.is_empty() || rec.host_pid == pid;
    let lobby_id = rec.lobby_id.clone();
    if remove {
        s.sessions.remove(&session_id);
        s.order.retain(|&id| id != session_id);
    }
    drop(s);
    if (remove || is_local)
        && let (Some(lan), Some(lid)) = (crate::net::lan_if_started(), lobby_id.as_deref())
    {
        let _ = lan.leave(lid);
    }
    true
}

fn session_from_lobby(lobby: &Lobby) -> SessionRecord {
    let sid = attr_i64(&lobby.attrs, "session_id")
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or_else(|| pid_from_peer(lobby.owner));
    let tid = attr_i64(&lobby.attrs, "type_id")
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(1);
    let host_pid = attr_i64(&lobby.attrs, "host_pid")
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or_else(|| pid_from_peer(lobby.owner));
    let host_url = attr_str(&lobby.attrs, "host_url").unwrap_or_default();
    let name = attr_str(&lobby.attrs, "name").unwrap_or_else(|| "LAN Session".to_string());
    let participants: Vec<u32> = lobby.members.iter().map(|m| pid_from_peer(m.id)).collect();
    let mut attrs = HashMap::new();
    for a in &lobby.attrs {
        if let Some(k) = a.key.strip_prefix("a_")
            && let Value::Str(ref v) = a.value
        {
            attrs.insert(k.to_string(), v.clone());
        }
    }
    SessionRecord {
        session_id: sid,
        type_id: tid,
        host_pid,
        host_url,
        name,
        max_players: lobby.max_members.clamp(1, 64),
        participants,
        lobby_id: Some(lobby.id.clone()),
        attrs,
    }
}

/// Lists sessions matching an optional `type_id`, merging local sessions and LAN lobbies.
pub fn search_sessions(type_id: Option<u32>) -> Vec<SessionRecord> {
    let mut found: HashMap<u32, SessionRecord> = HashMap::new();
    {
        let s = store().lock();
        for rec in s.sessions.values() {
            if type_id.is_none_or(|t| t == 0 || rec.type_id == t) {
                found.insert(rec.session_id, rec.clone());
            }
        }
    }

    if let Some(lan) = crate::net::lan_if_started() {
        for lobby in search_lan_lobbies(lan) {
            let rec = session_from_lobby(&lobby);
            if let Some(want) = type_id
                && want != 0
                && rec.type_id != want
            {
                continue;
            }
            found.entry(rec.session_id).or_insert(rec);
        }
    }

    let mut list: Vec<SessionRecord> = found.into_values().collect();
    list.sort_by_key(|r| r.session_id);
    list
}

/// Finds a single session by `session_id`.
pub fn find_session(session_id: u32) -> Option<SessionRecord> {
    search_sessions(None)
        .into_iter()
        .find(|s| s.session_id == session_id)
}

fn attr_i64(attrs: &[Attr], key: &str) -> Option<i64> {
    attrs.iter().find_map(|a| {
        if a.key == key
            && let Value::Int(v) = a.value
        {
            return Some(v);
        }
        None
    })
}

fn attr_str(attrs: &[Attr], key: &str) -> Option<String> {
    attrs.iter().find_map(|a| {
        if a.key == key
            && let Value::Str(ref s) = a.value
        {
            return Some(s.clone());
        }
        None
    })
}

struct PeerState {
    server_seq: u16,
    rc4_in: Rc4,
    rc4_out: Rc4,
    pid: u32,
    version: Option<PrudpVersion>,
    checksum_key: u8,
}

impl PeerState {
    fn new() -> Self {
        Self {
            server_seq: 1,
            rc4_in: Rc4::new(DEFAULT_RC4_KEY),
            rc4_out: Rc4::new(DEFAULT_RC4_KEY),
            pid: local_pid(),
            version: None,
            checksum_key: 0,
        }
    }
}

fn conn_sig_for(version: PrudpVersion, tag: u8) -> Vec<u8> {
    if version == PrudpVersion::V1 {
        vec![
            0x50, 0x50, 0x55, tag, 0x50, 0x50, 0x55, tag, 0x50, 0x50, 0x55, tag, 0x50, 0x50, 0x55,
            tag,
        ]
    } else {
        vec![0x50, 0x50, 0x55, tag]
    }
}

/// Stateful Quazal UDP endpoint (used for both Auth and Secure servers).
pub struct QuazalEndpoint {
    is_auth: bool,
    server_ip: Ipv4Addr,
    secure_port: u16,
    peers: HashMap<SocketAddr, PeerState>,
    peer_order: VecDeque<SocketAddr>,
}

impl QuazalEndpoint {
    pub fn new(is_auth: bool, server_ip: Ipv4Addr, secure_port: u16) -> Self {
        Self {
            is_auth,
            server_ip,
            secure_port,
            peers: HashMap::new(),
            peer_order: VecDeque::new(),
        }
    }

    fn peer_state(&mut self, addr: SocketAddr) -> &mut PeerState {
        if !self.peers.contains_key(&addr) {
            while self.peers.len() >= MAX_PEERS {
                if let Some(old) = self.peer_order.pop_front() {
                    self.peers.remove(&old);
                } else {
                    break;
                }
            }
            self.peer_order.push_back(addr);
            self.peers.insert(addr, PeerState::new());
        }
        self.peers.entry(addr).or_insert_with(PeerState::new)
    }

    /// Processes a single incoming PRUDP datagram and returns zero or more reply datagrams.
    pub fn handle_datagram(&mut self, data: &[u8], peer: SocketAddr) -> Vec<Vec<u8>> {
        let version_hint = self.peers.get(&peer).and_then(|st| st.version);
        let Some(pkt) = PrudpPacket::parse_with_hint(data, version_hint) else {
            return Vec::new();
        };
        if (pkt.flags & FLAG_ACK) != 0 {
            return Vec::new();
        }
        let inferred_key = pkt.infer_v0_checksum_key(data);

        let mut replies = Vec::new();
        match pkt.pkt_type {
            TYPE_SYN => {
                let mut st = PeerState::new();
                st.version = Some(pkt.version);
                if let Some(k) = inferred_key {
                    st.checksum_key = k;
                }
                let csum_key = st.checksum_key;
                self.peers.insert(peer, st);
                if !self.peer_order.contains(&peer) {
                    if self.peer_order.len() >= MAX_PEERS
                        && let Some(old) = self.peer_order.pop_front()
                    {
                        self.peers.remove(&old);
                    }
                    self.peer_order.push_back(peer);
                }
                let ack = prudp::build_ack(&pkt, conn_sig_for(pkt.version, 0x42));
                replies.push(ack.encode(csum_key));
            }
            TYPE_CONNECT => {
                let st = self.peer_state(peer);
                st.version = Some(pkt.version);
                if let Some(k) = inferred_key {
                    st.checksum_key = k;
                }
                let csum_key = st.checksum_key;
                let ack = prudp::build_ack(&pkt, conn_sig_for(pkt.version, 0x43));
                replies.push(ack.encode(csum_key));
            }
            TYPE_PING => {
                let csum_key = inferred_key
                    .or_else(|| self.peers.get(&peer).map(|st| st.checksum_key))
                    .unwrap_or(0);
                let ack = prudp::build_ack(&pkt, Vec::new());
                replies.push(ack.encode(csum_key));
            }
            TYPE_DISCONNECT => {
                let csum_key = inferred_key
                    .or_else(|| self.peers.get(&peer).map(|st| st.checksum_key))
                    .unwrap_or(0);
                self.peers.remove(&peer);
                self.peer_order.retain(|&p| p != peer);
                let ack = prudp::build_ack(&pkt, Vec::new());
                replies.push(ack.encode(csum_key));
            }
            TYPE_DATA => {
                let csum_key = {
                    let st = self.peer_state(peer);
                    st.version.get_or_insert(pkt.version);
                    if let Some(k) = inferred_key {
                        st.checksum_key = k;
                    }
                    st.checksum_key
                };
                replies.push(prudp::build_ack(&pkt, Vec::new()).encode(csum_key));

                if pkt.payload.is_empty() {
                    return replies;
                }

                // Try parsing RMC in plaintext first, then RC4-decrypted with a trial clone so
                // malformed or non-RMC datagrams cannot permanently desynchronize `rc4_in`.
                let (req, encrypted) = if let Some(r) = rmc::parse_rmc_request(&pkt.payload) {
                    (r, false)
                } else {
                    let mut decrypted = pkt.payload.clone();
                    let mut trial_rc4 = self.peer_state(peer).rc4_in.clone();
                    trial_rc4.apply(&mut decrypted);
                    if let Some(r) = rmc::parse_rmc_request(&decrypted) {
                        self.peer_state(peer).rc4_in = trial_rc4;
                        (r, true)
                    } else {
                        return replies;
                    }
                };

                let mut resp_bytes = self.dispatch_rmc(&req, peer);
                let st = self.peer_state(peer);
                let seq_id = st.server_seq;
                st.server_seq = st.server_seq.wrapping_add(1).max(1);
                if encrypted {
                    st.rc4_out.apply(&mut resp_bytes);
                }
                let data_pkt = prudp::build_data(&pkt, seq_id, resp_bytes);
                replies.push(data_pkt.encode(csum_key));
            }
            _ => {}
        }
        replies
    }

    /// Dispatches a decoded Quazal RMC request and returns the framed RMC response bytes.
    pub fn dispatch_rmc(&mut self, req: &RmcRequest, peer: SocketAddr) -> Vec<u8> {
        if crate::config::HookConfig::global().log.ubisoft_trace {
            crate::log!(
                "ubisoft rmc {} proto=0x{:02x} method={} call={} len={}",
                if self.is_auth { "auth" } else { "secure" },
                req.protocol_id,
                req.method_id,
                req.call_id,
                req.params.len()
            );
        }

        match req.protocol_id {
            PROTO_TICKET_GRANTING => self.handle_ticket_granting(req),
            PROTO_SECURE_CONNECTION => self.handle_secure_connection(req, peer),
            PROTO_NAT_TRAVERSAL => self.handle_nat_traversal(req),
            PROTO_GAME_SESSION | PROTO_MATCHMAKING | PROTO_GAME_SESSION_EX => {
                self.handle_game_session(req, peer)
            }
            PROTO_PRIVILEGES => self.handle_privileges(req),
            PROTO_UBI_ACCOUNT => self.handle_ubi_account(req),
            _ => rmc::encode_rmc_error(req.protocol_id, req.call_id, ERR_UNIMPLEMENTED),
        }
    }

    fn handle_ticket_granting(&mut self, req: &RmcRequest) -> Vec<u8> {
        let pid = local_pid();
        let secure_url = format!(
            "prudp:/address={};port={};CID=1;PID={};sid=1;stream=10;type=2",
            self.server_ip, self.secure_port, pid
        );
        let mut w = DdlWriter::new();
        match req.method_id {
            // Login (1) / LoginEx (2)
            1 | 2 => {
                w.write_u32(RESULT_OK);
                w.write_u32(pid);
                w.write_buffer(b"PP_QUAZAL_TICKET_V1");
                w.write_string(&secure_url);
                w.write_u32(0); // special_protocols list len
                w.write_string("peerparty-quazal");
                w.write_string(""); // return_msg
                rmc::encode_rmc_success(
                    req.protocol_id,
                    req.call_id,
                    req.method_id,
                    &w.into_bytes(),
                )
            }
            // RequestTicket (3)
            3 => {
                w.write_u32(RESULT_OK);
                w.write_buffer(b"PP_QUAZAL_TICKET_V1");
                rmc::encode_rmc_success(
                    req.protocol_id,
                    req.call_id,
                    req.method_id,
                    &w.into_bytes(),
                )
            }
            _ => rmc::encode_rmc_error(req.protocol_id, req.call_id, ERR_UNIMPLEMENTED),
        }
    }

    fn handle_secure_connection(&mut self, req: &RmcRequest, peer: SocketAddr) -> Vec<u8> {
        let pid = self.peer_state(peer).pid;
        let peer_ip = match peer.ip() {
            std::net::IpAddr::V4(v4) => v4,
            std::net::IpAddr::V6(_) => self.server_ip,
        };
        let public_url = format!("prudp:/address={};port={}", peer_ip, peer.port());

        let mut w = DdlWriter::new();
        match req.method_id {
            // Register (1) / RegisterEx (4)
            1 | 4 => {
                let mut r = DdlReader::new(&req.params);
                let client_url = r
                    .read_list_len()
                    .and_then(|n| if n > 0 { r.read_string() } else { None })
                    .unwrap_or_else(|| public_url.clone());
                store().lock().register_url(pid, client_url);
                let conn_id = NEXT_CONN_ID.fetch_add(1, Ordering::Relaxed);
                w.write_u32(RESULT_OK);
                w.write_u32(conn_id);
                w.write_string(&public_url);
                rmc::encode_rmc_success(
                    req.protocol_id,
                    req.call_id,
                    req.method_id,
                    &w.into_bytes(),
                )
            }
            // RequestUrls (2)
            2 => {
                let mut r = DdlReader::new(&req.params);
                let target_pid = r.read_u32().unwrap_or(pid);
                let url = store()
                    .lock()
                    .registered_urls
                    .get(&target_pid)
                    .cloned()
                    .unwrap_or_else(|| public_url.clone());
                w.write_u32(1);
                w.write_string(&url);
                rmc::encode_rmc_success(
                    req.protocol_id,
                    req.call_id,
                    req.method_id,
                    &w.into_bytes(),
                )
            }
            // TestConnectivity (3/5) / SendReport (6) / ReplaceURL (7)
            3 | 5 | 6 | 7 => {
                w.write_bool(true);
                rmc::encode_rmc_success(
                    req.protocol_id,
                    req.call_id,
                    req.method_id,
                    &w.into_bytes(),
                )
            }
            _ => rmc::encode_rmc_error(req.protocol_id, req.call_id, ERR_UNIMPLEMENTED),
        }
    }

    fn handle_nat_traversal(&mut self, req: &RmcRequest) -> Vec<u8> {
        let mut w = DdlWriter::new();
        match req.method_id {
            1..=3 => {
                w.write_u32(RESULT_OK);
                rmc::encode_rmc_success(
                    req.protocol_id,
                    req.call_id,
                    req.method_id,
                    &w.into_bytes(),
                )
            }
            4 => {
                w.write_buffer(&[0x50u8; 16]);
                rmc::encode_rmc_success(
                    req.protocol_id,
                    req.call_id,
                    req.method_id,
                    &w.into_bytes(),
                )
            }
            _ => rmc::encode_rmc_error(req.protocol_id, req.call_id, ERR_UNIMPLEMENTED),
        }
    }

    fn handle_game_session(&mut self, req: &RmcRequest, peer: SocketAddr) -> Vec<u8> {
        let pid = self.peer_state(peer).pid;
        let peer_ip = match peer.ip() {
            std::net::IpAddr::V4(v4) => v4,
            std::net::IpAddr::V6(_) => self.server_ip,
        };
        let default_url = format!("prudp:/address={};port={}", peer_ip, peer.port());

        let mut r = DdlReader::new(&req.params);
        let mut w = DdlWriter::new();
        match req.method_id {
            // CreateSession (1)
            1 => {
                let type_id = r.read_u32().unwrap_or(1);
                let max_players = r.read_u32().unwrap_or(8);
                let name = r
                    .read_string()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "LAN Session".to_string());
                let rec = create_session(type_id, name, max_players, default_url, HashMap::new());
                w.write_u32(rec.type_id);
                w.write_u32(rec.session_id);
                rmc::encode_rmc_success(
                    req.protocol_id,
                    req.call_id,
                    req.method_id,
                    &w.into_bytes(),
                )
            }
            // UpdateSession (2)
            2 => {
                let _type_id = r.read_u32().unwrap_or(1);
                let Some(session_id) = r.read_u32() else {
                    return rmc::encode_rmc_error(req.protocol_id, req.call_id, ERR_MISSING_DATA);
                };
                let name = r.read_string();
                if update_session(session_id, name, HashMap::new()).is_none() {
                    return rmc::encode_rmc_error(req.protocol_id, req.call_id, ERR_MISSING_DATA);
                }
                w.write_u32(RESULT_OK);
                rmc::encode_rmc_success(
                    req.protocol_id,
                    req.call_id,
                    req.method_id,
                    &w.into_bytes(),
                )
            }
            // LeaveSession (3) / DeleteSession (4)
            3 | 4 => {
                let _type_id = r.read_u32().unwrap_or(1);
                let Some(session_id) = r.read_u32() else {
                    return rmc::encode_rmc_error(req.protocol_id, req.call_id, ERR_MISSING_DATA);
                };
                let _ = leave_session(session_id, pid, req.method_id == 4);
                w.write_u32(RESULT_OK);
                rmc::encode_rmc_success(
                    req.protocol_id,
                    req.call_id,
                    req.method_id,
                    &w.into_bytes(),
                )
            }
            // JoinSession (5) / AddParticipants (6)
            5 | 6 => {
                let _type_id = r.read_u32().unwrap_or(1);
                let Some(session_id) = r.read_u32() else {
                    return rmc::encode_rmc_error(req.protocol_id, req.call_id, ERR_MISSING_DATA);
                };
                let Some(rec) = join_session(session_id, pid) else {
                    return rmc::encode_rmc_error(req.protocol_id, req.call_id, ERR_MISSING_DATA);
                };
                w.write_u32(rec.type_id);
                w.write_u32(rec.session_id);
                w.write_u32(rec.host_pid);
                w.write_string(&rec.host_url);
                w.write_u32(rec.participants.len() as u32);
                for p in &rec.participants {
                    w.write_u32(*p);
                }
                rmc::encode_rmc_success(
                    req.protocol_id,
                    req.call_id,
                    req.method_id,
                    &w.into_bytes(),
                )
            }
            // SearchSessions (7) / FindById (8)
            7 | 8 => {
                let list = if req.method_id == 8 {
                    let _type_id = r.read_u32().unwrap_or(1);
                    let sid = r.read_u32().unwrap_or(0);
                    find_session(sid).into_iter().collect()
                } else {
                    let type_id = r.read_u32();
                    search_sessions(type_id)
                };
                w.write_u32(list.len() as u32);
                for rec in &list {
                    w.write_u32(rec.type_id);
                    w.write_u32(rec.session_id);
                    w.write_u32(rec.host_pid);
                    w.write_string(&rec.host_url);
                    w.write_string(&rec.name);
                    w.write_u32(rec.max_players);
                    w.write_u32(rec.participants.len() as u32);
                }
                rmc::encode_rmc_success(
                    req.protocol_id,
                    req.call_id,
                    req.method_id,
                    &w.into_bytes(),
                )
            }
            _ => rmc::encode_rmc_error(req.protocol_id, req.call_id, ERR_UNIMPLEMENTED),
        }
    }

    fn handle_privileges(&self, req: &RmcRequest) -> Vec<u8> {
        // Strictly grant basic online multiplayer privilege only — never DLC, store, or
        // paid content privileges (LEGAL.md).
        let mut w = DdlWriter::new();
        match req.method_id {
            1 | 2 => {
                w.write_u32(1);
                w.write_u32(1);
                w.write_string("OnlinePlay");
                rmc::encode_rmc_success(
                    req.protocol_id,
                    req.call_id,
                    req.method_id,
                    &w.into_bytes(),
                )
            }
            _ => rmc::encode_rmc_error(req.protocol_id, req.call_id, ERR_UNIMPLEMENTED),
        }
    }

    fn handle_ubi_account(&self, req: &RmcRequest) -> Vec<u8> {
        let mut w = DdlWriter::new();
        let pid = local_pid();
        let name = local_player_name();
        let uuid = local_profile_uuid();
        match req.method_id {
            1 => {
                w.write_u32(pid);
                w.write_string(&name);
                w.write_string(&uuid);
                rmc::encode_rmc_success(
                    req.protocol_id,
                    req.call_id,
                    req.method_id,
                    &w.into_bytes(),
                )
            }
            2 => {
                w.write_u32(1);
                w.write_u32(pid);
                w.write_string(&name);
                w.write_string(&uuid);
                rmc::encode_rmc_success(
                    req.protocol_id,
                    req.call_id,
                    req.method_id,
                    &w.into_bytes(),
                )
            }
            _ => rmc::encode_rmc_error(req.protocol_id, req.call_id, ERR_UNIMPLEMENTED),
        }
    }
}

/// Starts the Quazal Auth and Secure UDP listeners once on `ip`.
pub fn ensure_udp_servers(ip: Ipv4Addr) -> (u16, u16) {
    static STARTED: OnceLock<(u16, u16)> = OnceLock::new();
    *STARTED.get_or_init(|| {
        // Bind Secure first so Auth knows its exact port.
        let secure_port = bind_quazal_udp(ip, SECURE_PORT_DEFAULT, false, 0);
        if secure_port != 0 {
            SECURE_UDP_PORT.store(secure_port, Ordering::Relaxed);
        }
        let effective_secure = if secure_port != 0 {
            secure_port
        } else {
            SECURE_PORT_DEFAULT
        };
        let auth_port = bind_quazal_udp(ip, AUTH_PORT_DEFAULT, true, effective_secure);
        if auth_port != 0 {
            AUTH_UDP_PORT.store(auth_port, Ordering::Relaxed);
        }
        (auth_port, secure_port)
    })
}

fn bind_quazal_udp(ip: Ipv4Addr, preferred_port: u16, is_auth: bool, secure_port: u16) -> u16 {
    let sock = UdpSocket::bind(SocketAddrV4::new(ip, preferred_port))
        .or_else(|_| UdpSocket::bind(SocketAddrV4::new(ip, 0)));
    let sock = match sock {
        Ok(s) => s,
        Err(e) => {
            crate::log!(
                "ubisoft quazal {} udp bind failed on {ip}:{preferred_port}: {e}",
                if is_auth { "auth" } else { "secure" }
            );
            return 0;
        }
    };
    let port = match sock.local_addr() {
        Ok(addr) => addr.port(),
        Err(_) => return 0,
    };
    let name = if is_auth {
        "peerparty-ubisoft-quazal-auth"
    } else {
        "peerparty-ubisoft-quazal-secure"
    };
    let mut endpoint = QuazalEndpoint::new(is_auth, ip, secure_port);
    let builder = std::thread::Builder::new().name(name.into());
    if let Err(e) = builder.spawn(move || {
        let mut buf = [0u8; prudp::MAX_PACKET_SIZE];
        loop {
            let Ok((n, peer)) = sock.recv_from(&mut buf) else {
                continue;
            };
            for reply in endpoint.handle_datagram(&buf[..n], peer) {
                let _ = sock.send_to(&reply, peer);
            }
        }
    }) {
        crate::log!("ubisoft quazal udp thread spawn failed ({name}): {e}");
        return 0;
    }
    peerparty_core::own::udp(port).forever();
    crate::log!(
        "ubisoft quazal {} udp on {ip}:{port}",
        if is_auth { "auth" } else { "secure" }
    );
    port
}

/// Starts the background LAN event pump for `Front::Ubisoft` to keep local session
/// membership and search results synchronized with PeerParty's LAN engine.
pub fn ensure_pump() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        crate::net::subscribe(Front::Ubisoft);
        let builder = std::thread::Builder::new().name("peerparty-ubisoft-pump".into());
        if let Err(e) = builder.spawn(pump_loop) {
            crate::log!("ubisoft lan pump thread spawn failed: {e}");
        }
    });
}

fn apply_member_status(
    s: &mut SessionStore,
    lobby: &str,
    pid: u32,
    local: u32,
    status: MemberStatus,
) {
    if matches!(status, MemberStatus::Closed) {
        let closed_ids: Vec<u32> = s
            .sessions
            .iter()
            .filter_map(|(&sid, rec)| (rec.lobby_id.as_deref() == Some(lobby)).then_some(sid))
            .collect();
        for sid in closed_ids {
            s.sessions.remove(&sid);
            s.order.retain(|&id| id != sid);
        }
        return;
    }
    let mut remove_ids = Vec::new();
    for (&sid, rec) in s.sessions.iter_mut() {
        if rec.lobby_id.as_deref() != Some(lobby) {
            continue;
        }
        match status {
            MemberStatus::Joined => {
                if !rec.participants.contains(&pid) {
                    rec.participants.push(pid);
                }
            }
            MemberStatus::Left | MemberStatus::Disconnected | MemberStatus::Kicked => {
                rec.participants.retain(|&p| p != pid);
                if rec.participants.is_empty() || pid == local {
                    remove_ids.push(sid);
                }
            }
            MemberStatus::Promoted => {
                rec.host_pid = pid;
            }
            MemberStatus::Closed => {}
        }
    }
    for sid in remove_ids {
        s.sessions.remove(&sid);
        s.order.retain(|&id| id != sid);
    }
}

#[cfg(test)]
pub(super) fn upsert_session_for_test(rec: SessionRecord) {
    store().lock().upsert_session(rec);
}

#[cfg(test)]
pub(super) fn apply_member_status_for_test(
    lobby: &str,
    pid: u32,
    local: u32,
    status: MemberStatus,
) {
    let mut s = store().lock();
    apply_member_status(&mut s, lobby, pid, local, status);
}

fn pump_loop() {
    loop {
        for ev in crate::net::take(Front::Ubisoft) {
            match ev {
                Event::SearchDone { search, results } => {
                    let now = Instant::now();
                    let mut s = store().lock();
                    s.search_results
                        .retain(|_, (ts, _)| now.saturating_duration_since(*ts) < STALE_SEARCH_AGE);
                    if s.search_results.len() < MAX_PENDING_SEARCHES {
                        s.search_results.insert(search, (now, results));
                    }
                }
                Event::MemberStatus {
                    lobby,
                    member,
                    status,
                } => {
                    let pid = pid_from_peer(member);
                    let mut s = store().lock();
                    apply_member_status(&mut s, &lobby, pid, local_pid(), status);
                }
                _ => {}
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}
