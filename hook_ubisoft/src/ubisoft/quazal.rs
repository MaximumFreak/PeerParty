//! Quazal / Rendez-Vous UDP Auth & Secure servers and RMC protocol dispatch.
//!
//! Bridges Quazal `GameSession` / `MatchMaking` / `MatchMakeExtension` protocols
//! (`0x6E`, `0x6D`, `0x77`, `0x15`) onto PeerParty's LAN engine (`ubisoft.session`) while
//! handling `TicketGranting` (`0x0A`), `SecureConnection` (`0x0B`), `NATTraversal` (`0x03`),
//! `Friends` (`0x14`), `Presence` (`0x16`), `Notification` (`0x17`), `Tracking` (`0x19`),
//! `Storage` (`0x1A` / `0x6B`), `Privileges` (`0x73`, basic online multiplayer only), and
//! `UbiAccountManagement` (`0x76`).

use std::collections::{HashMap, VecDeque};
use std::hash::{BuildHasher, RandomState};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU16, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::net::Front;
use peerparty_core::sync::traced::Mutex;
use peerparty_core::{
    Attr, Event, Lan, Lobby, Member, MemberStatus, PeerId, Permission, Query, Value,
};

use super::NS;
use super::prudp::{
    self, DEFAULT_RC4_KEY, FLAG_ACK, MAX_FRAGMENT_PAYLOAD, PrudpPacket, PrudpVersion, Rc4,
    TYPE_CONNECT, TYPE_DATA, TYPE_DISCONNECT, TYPE_PING, TYPE_SYN,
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
pub const PROTO_FRIENDS: u16 = 0x14;
pub const PROTO_MATCHMAKING_EXT: u16 = 0x15;
pub const PROTO_PRESENCE: u16 = 0x16;
pub const PROTO_NOTIFICATION: u16 = 0x17;
pub const PROTO_TRACKING: u16 = 0x19;
pub const PROTO_STORAGE: u16 = 0x1A;
pub const PROTO_DATA_STORE: u16 = 0x6B;
pub const PROTO_MATCHMAKING: u16 = 0x6D;
pub const PROTO_GAME_SESSION: u16 = 0x6E;
pub const PROTO_PRIVILEGES: u16 = 0x73;
pub const PROTO_UBI_ACCOUNT: u16 = 0x76;
pub const PROTO_GAME_SESSION_EX: u16 = 0x77;

/// Structured ticket blob header carrying per-session RC4 key and assigned PID.
const TICKET_MAGIC: &[u8; 5] = b"PPQT\x01";
pub const TICKET_BLOB_LEN: usize = 5 + 16 + 4;

const MAX_PEERS: usize = 256;
const MAX_SESSIONS: usize = 128;
const MAX_PENDING_SEARCHES: usize = 32;
const MAX_RECENT_SEQS: usize = 64;
const STALE_SEARCH_AGE: Duration = Duration::from_secs(30);
const LAN_SEARCH_THROTTLE: Duration = Duration::from_millis(500);
const UDP_READ_TIMEOUT: Duration = Duration::from_millis(50);

static AUTH_UDP_PORT: AtomicU16 = AtomicU16::new(AUTH_PORT_DEFAULT);
static SECURE_UDP_PORT: AtomicU16 = AtomicU16::new(SECURE_PORT_DEFAULT);
static NEXT_SESSION_ID: AtomicU32 = AtomicU32::new(1000);
static NEXT_CONN_ID: AtomicU32 = AtomicU32::new(1);
static NEXT_PEER_PID: AtomicU32 = AtomicU32::new(50_000);
static NEXT_KEY_NONCE: AtomicU64 = AtomicU64::new(1);

/// Returns the bound Quazal Auth UDP port (or default before start).
pub fn auth_port() -> u16 {
    AUTH_UDP_PORT.load(Ordering::Relaxed)
}

/// Returns the bound Quazal Secure UDP port (or default before start).
#[cfg(test)]
pub fn secure_port() -> u16 {
    SECURE_UDP_PORT.load(Ordering::Relaxed)
}

/// Encodes a structured Quazal ticket carrying a per-session 16-byte RC4 key and PID.
pub fn encode_session_ticket(pid: u32, session_key: &[u8; 16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(TICKET_BLOB_LEN);
    out.extend_from_slice(TICKET_MAGIC);
    out.extend_from_slice(session_key);
    out.extend_from_slice(&pid.to_le_bytes());
    out
}

/// Decodes a structured Quazal ticket blob into `(pid, session_rc4_key)`.
pub fn decode_session_ticket(ticket: &[u8]) -> Option<(u32, [u8; 16])> {
    if ticket.len() != TICKET_BLOB_LEN || !ticket.starts_with(TICKET_MAGIC) {
        return None;
    }
    let mut key = [0u8; 16];
    key.copy_from_slice(&ticket[5..21]);
    let pid = u32::from_le_bytes([ticket[21], ticket[22], ticket[23], ticket[24]]);
    Some((pid, key))
}

fn generate_session_rc4_key() -> [u8; 16] {
    let nonce = NEXT_KEY_NONCE.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0u128, |d| d.as_nanos());
    let h1 = RandomState::new().hash_one((nonce, nanos, 0xA5A5_u32));
    let h2 = RandomState::new().hash_one((nonce.wrapping_mul(31), nanos ^ 0x5A5A, 0xC3C3_u32));
    let mut out = [0u8; 16];
    out[0..8].copy_from_slice(&h1.to_le_bytes());
    out[8..16].copy_from_slice(&h2.to_le_bytes());
    out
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
    pub session_uuid: Option<String>,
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
    uuid_index: HashMap<String, u32>,
    order: VecDeque<u32>,
    registered_urls: HashMap<u32, String>,
    url_order: VecDeque<u32>,
    session_keys: HashMap<u32, [u8; 16]>,
    key_order: VecDeque<u32>,
    search_results: HashMap<u64, (Instant, Vec<Lobby>)>,
    last_lan_search: Option<Instant>,
    cached_lan_lobbies: Vec<Lobby>,
    local_presence: String,
}

impl SessionStore {
    fn new() -> Self {
        Self {
            sessions: HashMap::new(),
            uuid_index: HashMap::new(),
            order: VecDeque::new(),
            registered_urls: HashMap::new(),
            url_order: VecDeque::new(),
            session_keys: HashMap::new(),
            key_order: VecDeque::new(),
            search_results: HashMap::new(),
            last_lan_search: None,
            cached_lan_lobbies: Vec::new(),
            local_presence: "Online".to_string(),
        }
    }

    fn upsert_session(&mut self, rec: SessionRecord) {
        let id = rec.session_id;
        if !self.sessions.contains_key(&id) {
            while self.sessions.len() >= MAX_SESSIONS {
                if let Some(old) = self.order.pop_front() {
                    if let Some(old_rec) = self.sessions.remove(&old)
                        && let Some(u) = old_rec.session_uuid
                    {
                        self.uuid_index.remove(&u.to_ascii_lowercase());
                    }
                } else {
                    break;
                }
            }
            self.order.push_back(id);
        } else if let Some(prev_uuid) = self
            .sessions
            .get(&id)
            .and_then(|old| old.session_uuid.as_deref())
        {
            self.uuid_index.remove(&prev_uuid.to_ascii_lowercase());
        }
        if let Some(ref u) = rec.session_uuid {
            self.uuid_index.insert(u.to_ascii_lowercase(), id);
        }
        self.sessions.insert(id, rec);
    }

    fn remove_session(&mut self, id: u32) -> Option<SessionRecord> {
        let removed = self.sessions.remove(&id)?;
        self.order.retain(|&x| x != id);
        if let Some(ref u) = removed.session_uuid {
            self.uuid_index.remove(&u.to_ascii_lowercase());
        }
        Some(removed)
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

    fn store_session_key(&mut self, pid: u32, key: [u8; 16]) {
        if !self.session_keys.contains_key(&pid) {
            while self.session_keys.len() >= MAX_PEERS {
                if let Some(old) = self.key_order.pop_front() {
                    self.session_keys.remove(&old);
                } else {
                    break;
                }
            }
            self.key_order.push_back(pid);
        }
        self.session_keys.insert(pid, key);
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
    if let Some(ref u) = rec.session_uuid {
        attrs.push(Attr {
            key: "session_uuid".into(),
            value: Value::Str(u.clone()),
            public: true,
        });
    }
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

/// Non-blocking LAN lobby search suitable for the single-threaded Quazal UDP recv loop.
/// Never sleeps: triggers a throttled async `lan.search` and immediately returns any
/// completed cached results merged with `lan.my_lobbies(NS)`.
fn search_lan_lobbies_nonblocking(lan: &Lan) -> Vec<Lobby> {
    let now = Instant::now();
    let should_kick = {
        let mut s = store().lock();
        // Harvest any completed search results without waiting.
        if let Some((_, latest)) = s.search_results.drain().max_by_key(|(_, (ts, _))| *ts) {
            s.cached_lan_lobbies = latest.1;
        }
        let due = s
            .last_lan_search
            .is_none_or(|ts| now.saturating_duration_since(ts) >= LAN_SEARCH_THROTTLE);
        if due {
            s.last_lan_search = Some(now);
        }
        due
    };
    if should_kick {
        let _ = lan.search(Query::new(NS));
    }
    let mut out = store().lock().cached_lan_lobbies.clone();
    for mine in lan.my_lobbies(NS) {
        if !out.iter().any(|l| l.id == mine.id) {
            out.push(mine);
        }
    }
    out
}

/// Creates a session with explicit host PID and optional UUID identifier.
pub fn create_session_with_host(
    type_id: u32,
    name: String,
    max_players: u32,
    host_pid: u32,
    host_url: String,
    attrs: HashMap<String, String>,
    session_uuid: Option<String>,
) -> SessionRecord {
    let session_id = NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed);
    let capped_max = max_players.clamp(1, 64);
    let lobby_id = lobby_id_from_session(session_id);
    let lan_ip = super::reachable_lan_ip(Ipv4Addr::LOCALHOST);
    let sanitized_url = super::sanitize_host_url(&host_url, lan_ip);

    let rec = SessionRecord {
        session_id,
        session_uuid,
        type_id,
        host_pid,
        host_url: sanitized_url,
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

/// Resolves a Storm/Quazal UUID session ID string to its numeric `session_id`.
pub fn resolve_session_uuid(uuid: &str) -> Option<u32> {
    store()
        .lock()
        .uuid_index
        .get(&uuid.to_ascii_lowercase())
        .copied()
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
    let target = search_lan_lobbies_nonblocking(lan).into_iter().find(|l| {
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
        let _ = s.remove_session(session_id);
    }
    drop(s);
    if (remove || is_local)
        && let (Some(lan), Some(lid)) = (crate::net::lan_if_started(), lobby_id.as_deref())
    {
        let _ = lan.leave(lid);
    }
    true
}

/// Removes only `target_pid` from a session (for `DELETE /sessions/<id>/players/<pid>`).
/// Leaves the session alive if other players remain.
pub fn remove_player_from_session(session_id: u32, target_pid: u32) -> bool {
    let mut s = store().lock();
    let Some(rec) = s.sessions.get_mut(&session_id) else {
        return false;
    };
    let before = rec.participants.len();
    rec.participants.retain(|&p| p != target_pid);
    let removed_any = rec.participants.len() != before;
    let empty = rec.participants.is_empty();
    let lobby_id = rec.lobby_id.clone();
    if empty {
        let _ = s.remove_session(session_id);
    }
    drop(s);
    if empty && let (Some(lan), Some(lid)) = (crate::net::lan_if_started(), lobby_id.as_deref()) {
        let _ = lan.leave(lid);
    }
    removed_any || empty
}

fn session_from_lobby(lobby: &Lobby) -> SessionRecord {
    let sid = attr_i64(&lobby.attrs, "session_id")
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or_else(|| pid_from_peer(lobby.owner));
    let session_uuid = attr_str(&lobby.attrs, "session_uuid");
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
        session_uuid,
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
        for lobby in search_lan_lobbies_nonblocking(lan) {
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
    session_rc4_key: Option<[u8; 16]>,
    pid: u32,
    version: Option<PrudpVersion>,
    checksum_key: u8,
    checksum_key_set: bool,
    v0_csum4: bool,
    frag_buf: Vec<u8>,
    frag_dropping: bool,
    recent_seqs: VecDeque<u16>,
    recent_replies: HashMap<u16, Vec<Vec<u8>>>,
}

impl PeerState {
    fn new() -> Self {
        Self {
            server_seq: 1,
            rc4_in: Rc4::new(DEFAULT_RC4_KEY),
            rc4_out: Rc4::new(DEFAULT_RC4_KEY),
            session_rc4_key: None,
            pid: NEXT_PEER_PID.fetch_add(1, Ordering::Relaxed),
            version: None,
            checksum_key: 0,
            checksum_key_set: false,
            v0_csum4: false,
            frag_buf: Vec::new(),
            frag_dropping: false,
            recent_seqs: VecDeque::new(),
            recent_replies: HashMap::new(),
        }
    }

    fn rotate_rc4(&mut self, key: [u8; 16]) {
        self.rc4_in = Rc4::new(&key);
        self.rc4_out = Rc4::new(&key);
        self.session_rc4_key = Some(key);
    }

    fn record_seq(&mut self, seq_id: u16, replies: Vec<Vec<u8>>) {
        if self.recent_replies.contains_key(&seq_id) {
            return;
        }
        while self.recent_seqs.len() >= MAX_RECENT_SEQS {
            if let Some(old) = self.recent_seqs.pop_front() {
                self.recent_replies.remove(&old);
            } else {
                break;
            }
        }
        self.recent_seqs.push_back(seq_id);
        self.recent_replies.insert(seq_id, replies);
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

    #[cfg(test)]
    pub(super) fn peer_pid(&self, addr: &SocketAddr) -> Option<u32> {
        self.peers.get(addr).map(|st| st.pid)
    }

    #[cfg(test)]
    pub(super) fn peer_has_session_key(&self, addr: &SocketAddr) -> bool {
        self.peers
            .get(addr)
            .is_some_and(|st| st.session_rc4_key.is_some())
    }

    /// Processes a single incoming PRUDP datagram and returns zero or more reply datagrams.
    pub fn handle_datagram(&mut self, data: &[u8], peer: SocketAddr) -> Vec<Vec<u8>> {
        let (version_hint, csum4_hint) = self
            .peers
            .get(&peer)
            .map(|st| (st.version, Some(st.v0_csum4)))
            .unwrap_or((None, None));
        let Some(pkt) = PrudpPacket::parse_with_hints(data, version_hint, csum4_hint) else {
            return Vec::new();
        };
        if (pkt.flags & FLAG_ACK) != 0 {
            return Vec::new();
        }
        let is_v0 = matches!(pkt.version, PrudpVersion::V0Classic | PrudpVersion::V0Nex);
        let inferred_key = pkt.infer_v0_checksum_key(data);

        // Validate V0 checksum against the established peer key so stray/corrupt packets
        // cannot reset PeerState or overwrite checksum_key.
        if is_v0
            && let Some(st) = self.peers.get(&peer)
            && st.checksum_key_set
            && !pkt.verify_v0_checksum(data, st.checksum_key)
        {
            return Vec::new();
        }

        let mut replies = Vec::new();
        match pkt.pkt_type {
            TYPE_SYN => {
                let mut st = PeerState::new();
                st.version = Some(pkt.version);
                st.v0_csum4 = pkt.checksum_len == 4;
                if let Some(k) = inferred_key {
                    st.checksum_key = k;
                    st.checksum_key_set = true;
                } else if pkt.checksum_len == 4 {
                    st.checksum_key = 0;
                    st.checksum_key_set = true;
                }
                let csum_key = st.checksum_key;
                let csum4 = st.v0_csum4;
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
                replies.push(ack.encode_with_csum_len(csum_key, csum4));
            }
            TYPE_CONNECT => {
                let (csum_key, csum4) = {
                    let st = self.peer_state(peer);
                    st.version = Some(pkt.version);
                    st.v0_csum4 = pkt.checksum_len == 4;
                    if !st.checksum_key_set {
                        if let Some(k) = inferred_key {
                            st.checksum_key = k;
                            st.checksum_key_set = true;
                        } else if pkt.checksum_len == 4 {
                            st.checksum_key = 0;
                            st.checksum_key_set = true;
                        }
                    }
                    (st.checksum_key, st.v0_csum4)
                };
                // Check if the CONNECT payload contains a structured session ticket to rotate RC4.
                if let Some((tpid, key)) = decode_session_ticket(&pkt.payload) {
                    let st = self.peer_state(peer);
                    st.pid = tpid;
                    st.rotate_rc4(key);
                }
                let ack = prudp::build_ack(&pkt, conn_sig_for(pkt.version, 0x43));
                replies.push(ack.encode_with_csum_len(csum_key, csum4));
            }
            TYPE_PING => {
                let (csum_key, csum4) = self
                    .peers
                    .get(&peer)
                    .map(|st| (st.checksum_key, st.v0_csum4))
                    .unwrap_or((inferred_key.unwrap_or(0), pkt.checksum_len == 4));
                let ack = prudp::build_ack(&pkt, Vec::new());
                replies.push(ack.encode_with_csum_len(csum_key, csum4));
            }
            TYPE_DISCONNECT => {
                let (csum_key, csum4) = self
                    .peers
                    .get(&peer)
                    .map(|st| (st.checksum_key, st.v0_csum4))
                    .unwrap_or((inferred_key.unwrap_or(0), pkt.checksum_len == 4));
                self.peers.remove(&peer);
                self.peer_order.retain(|&p| p != peer);
                let ack = prudp::build_ack(&pkt, Vec::new());
                replies.push(ack.encode_with_csum_len(csum_key, csum4));
            }
            TYPE_DATA => {
                let (csum_key, csum4) = {
                    let st = self.peer_state(peer);
                    st.version.get_or_insert(pkt.version);
                    if !st.checksum_key_set {
                        st.v0_csum4 = pkt.checksum_len == 4;
                        if let Some(k) = inferred_key {
                            st.checksum_key = k;
                            st.checksum_key_set = true;
                        } else if pkt.checksum_len == 4 {
                            st.checksum_key = 0;
                            st.checksum_key_set = true;
                        }
                    }
                    (st.checksum_key, st.v0_csum4)
                };

                // Duplicate seq_id suppression: re-send cached ACK/replies without re-dispatching RMC.
                if let Some(cached) = self
                    .peers
                    .get(&peer)
                    .and_then(|st| st.recent_replies.get(&pkt.seq_id))
                    .cloned()
                {
                    return cached;
                }

                replies
                    .push(prudp::build_ack(&pkt, Vec::new()).encode_with_csum_len(csum_key, csum4));

                if pkt.payload.is_empty() {
                    return replies;
                }

                // Reassemble fragmented TYPE_DATA payloads (`fragment_id != 0` = more chunks follow).
                let full_payload = {
                    let st = self.peer_state(peer);
                    if pkt.fragment_id != 0 {
                        if !st.frag_dropping {
                            if st.frag_buf.len().saturating_add(pkt.payload.len())
                                <= rmc::MAX_RMC_SIZE
                            {
                                st.frag_buf.extend_from_slice(&pkt.payload);
                            } else {
                                st.frag_buf.clear();
                                st.frag_dropping = true;
                            }
                        }
                        st.record_seq(pkt.seq_id, replies.clone());
                        return replies;
                    } else if st.frag_dropping {
                        st.frag_dropping = false;
                        st.frag_buf.clear();
                        st.record_seq(pkt.seq_id, replies.clone());
                        return replies;
                    } else if !st.frag_buf.is_empty() {
                        if st.frag_buf.len().saturating_add(pkt.payload.len()) <= rmc::MAX_RMC_SIZE
                        {
                            st.frag_buf.extend_from_slice(&pkt.payload);
                            std::mem::take(&mut st.frag_buf)
                        } else {
                            st.frag_buf.clear();
                            st.record_seq(pkt.seq_id, replies.clone());
                            return replies;
                        }
                    } else {
                        pkt.payload.clone()
                    }
                };

                // Try parsing RMC in plaintext first, then RC4-decrypted with a trial clone so
                // malformed or non-RMC datagrams cannot permanently desynchronize `rc4_in`.
                let plain_reqs = rmc::parse_rmc_requests(&full_payload);
                let (reqs, encrypted) = if !plain_reqs.is_empty() {
                    (plain_reqs, false)
                } else {
                    let mut decrypted = full_payload;
                    let mut trial_rc4 = self.peer_state(peer).rc4_in.clone();
                    trial_rc4.apply(&mut decrypted);
                    let dec_reqs = rmc::parse_rmc_requests(&decrypted);
                    if !dec_reqs.is_empty() {
                        self.peer_state(peer).rc4_in = trial_rc4;
                        (dec_reqs, true)
                    } else {
                        return replies;
                    }
                };

                // Snapshot the active outbound cipher so a mid-batch RC4 key rotation (e.g.
                // `SecureConnection::Register` with a ticket) still encrypts this response with
                // the key the client used for the request; subsequent datagrams use the new key.
                let (pre_key, mut resp_rc4) = {
                    let st = self.peer_state(peer);
                    (st.session_rc4_key, st.rc4_out.clone())
                };
                // Process all concatenated RMC requests in order.
                let mut combined_resp = Vec::new();
                for req in &reqs {
                    let resp_bytes = self.dispatch_rmc(req, peer);
                    combined_resp.extend_from_slice(&resp_bytes);
                }
                if encrypted {
                    resp_rc4.apply(&mut combined_resp);
                    let st = self.peer_state(peer);
                    if st.session_rc4_key == pre_key {
                        st.rc4_out = resp_rc4;
                    }
                }

                // Fragment oversized outbound payloads across multiple PRUDP DATA packets.
                for (frag_id, chunk) in
                    prudp::fragment_payload(&combined_resp, MAX_FRAGMENT_PAYLOAD)
                {
                    let seq_id = {
                        let st = self.peer_state(peer);
                        let s = st.server_seq;
                        st.server_seq = st.server_seq.wrapping_add(1).max(1);
                        s
                    };
                    let data_pkt = prudp::build_data(&pkt, seq_id, frag_id, chunk);
                    replies.push(data_pkt.encode_with_csum_len(csum_key, csum4));
                }
                self.peer_state(peer)
                    .record_seq(pkt.seq_id, replies.clone());
            }
            _ => {}
        }
        replies
    }
}

#[path = "quazal_rmc.rs"]
mod rmc_dispatch;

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
    let _ = sock.set_read_timeout(Some(UDP_READ_TIMEOUT));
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
    rmc_dispatch::apply_member_status(&mut s, lobby, pid, local, status);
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
                        s.search_results.insert(search, (now, results.clone()));
                    }
                    s.cached_lan_lobbies = results;
                }
                Event::MemberStatus {
                    lobby,
                    member,
                    status,
                } => {
                    let pid = pid_from_peer(member);
                    let mut s = store().lock();
                    rmc_dispatch::apply_member_status(&mut s, &lobby, pid, local_pid(), status);
                }
                _ => {}
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}
