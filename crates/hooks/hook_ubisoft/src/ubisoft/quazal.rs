//! Quazal / Rendez-Vous UDP Auth & Secure servers and RMC protocol dispatch.
//!
//! Bridges Quazal `GameSession` / `MatchMaking` / `MatchMakeExtension` protocols
//! (`0x6E`, `0x6D`, `0x77`, `0x15`) onto PeerParty's LAN engine (`ubisoft.session`) while
//! handling `TicketGranting` (`0x0A`), `SecureConnection` (`0x0B`), `NATTraversal` (`0x03`),
//! `Friends` (`0x14`), `Presence` (`0x16`), `Notification` (`0x17`), `Tracking` (`0x19`),
//! `Storage` (`0x1A` / `0x6B`), `Privileges` (`0x73`, basic online multiplayer only), and
//! `UbiAccountManagement` (`0x76`).

use std::collections::{HashMap, VecDeque};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU16, AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::net::Front;
use peerparty_core::{Event, MemberStatus, PeerId};

use super::NS;
use super::prudp::{
    self, DEFAULT_RC4_KEY, FLAG_ACK, MAX_FRAGMENT_PAYLOAD, PrudpPacket, PrudpVersion, Rc4,
    TYPE_CONNECT, TYPE_DATA, TYPE_DISCONNECT, TYPE_PING, TYPE_SYN,
};
use super::rmc::{
    self, DdlReader, DdlWriter, ERR_MISSING_DATA, ERR_UNIMPLEMENTED, RESULT_OK, RmcRequest,
};

#[path = "quazal_sessions.rs"]
mod sessions;
pub use sessions::{
    SessionRecord, create_session_with_host, find_session, join_session, leave_session,
    remove_player_from_session, resolve_session_uuid, search_sessions, update_session,
};
use sessions::{SessionStore, store};

/// Default Quazal Auth UDP port (falls back to ephemeral if occupied).
pub const AUTH_PORT_DEFAULT: u16 = 21035;
/// Default Quazal Secure UDP port (falls back to ephemeral if occupied).
pub const SECURE_PORT_DEFAULT: u16 = 21036;

/// NATTraversal protocol ID.
pub const PROTO_NAT_TRAVERSAL: u16 = 0x03;
/// TicketGranting protocol ID.
pub const PROTO_TICKET_GRANTING: u16 = 0x0A;
/// SecureConnection protocol ID.
pub const PROTO_SECURE_CONNECTION: u16 = 0x0B;
/// Friends protocol ID.
pub const PROTO_FRIENDS: u16 = 0x14;
/// MatchMakeExtension protocol ID.
pub const PROTO_MATCHMAKING_EXT: u16 = 0x15;
/// Presence protocol ID.
pub const PROTO_PRESENCE: u16 = 0x16;
/// Notification protocol ID.
pub const PROTO_NOTIFICATION: u16 = 0x17;
/// Tracking protocol ID.
pub const PROTO_TRACKING: u16 = 0x19;
/// Storage protocol ID.
pub const PROTO_STORAGE: u16 = 0x1A;
/// DataStore protocol ID.
pub const PROTO_DATA_STORE: u16 = 0x6B;
/// MatchMaking protocol ID.
pub const PROTO_MATCHMAKING: u16 = 0x6D;
/// GameSession protocol ID.
pub const PROTO_GAME_SESSION: u16 = 0x6E;
/// Privileges protocol ID.
pub const PROTO_PRIVILEGES: u16 = 0x73;
/// UbiAccountManagement protocol ID.
pub const PROTO_UBI_ACCOUNT: u16 = 0x76;
/// GameSessionEx protocol ID.
pub const PROTO_GAME_SESSION_EX: u16 = 0x77;

/// Structured ticket blob header carrying per-session RC4 key and assigned PID.
const TICKET_MAGIC: &[u8; 5] = b"PPQT\x01";
/// Encoded byte length of a structured Quazal session ticket blob.
pub const TICKET_BLOB_LEN: usize = 5 + 16 + 4;

const MAX_PEERS: usize = 256;
const MAX_PENDING_SEARCHES: usize = 32;
const MAX_RECENT_SEQS: usize = 64;
const STALE_SEARCH_AGE: Duration = Duration::from_secs(30);
const UDP_READ_TIMEOUT: Duration = Duration::from_millis(50);

static AUTH_UDP_PORT: AtomicU16 = AtomicU16::new(AUTH_PORT_DEFAULT);
static SECURE_UDP_PORT: AtomicU16 = AtomicU16::new(SECURE_PORT_DEFAULT);
static NEXT_SESSION_ID: AtomicU32 = AtomicU32::new(1000);
static NEXT_CONN_ID: AtomicU32 = AtomicU32::new(1);
static NEXT_PEER_PID: AtomicU32 = AtomicU32::new(50_000);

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

fn valid_session_ticket(ticket: &[u8]) -> Option<(u32, [u8; 16])> {
    let (tpid, key) = decode_session_ticket(ticket)?;
    let expected = store().lock().session_keys.get(&tpid).copied()?;
    if peerparty_protocol::transport::ct_eq(&expected, &key) {
        Some((tpid, key))
    } else {
        None
    }
}

fn generate_session_rc4_key() -> [u8; 16] {
    let bytes = peerparty_hook_rt::util::crypto::random_bytes(16);
    let mut out = [0u8; 16];
    out.copy_from_slice(&bytes);
    out
}

/// Derives a stable Quazal PID from a PeerParty `PeerId`. It is 24 bits long: some games' menus
/// pass a friend's through a float, which rounds any more, and an invite then names nobody.
pub fn pid_from_peer(peer: PeerId) -> u32 {
    let raw = u32::from_le_bytes([peer.0[0], peer.0[1], peer.0[2], peer.0[3]]);
    (raw & 0x00FF_FFFF).max(1000)
}

/// Derives a deterministic UUID string from a PeerParty `PeerId`.
pub fn uuid_from_peer(peer: PeerId) -> String {
    let mut b = peer.0;
    b[6] = (b[6] & 0x0F) | 0x40;
    b[8] = (b[8] & 0x3F) | 0x80;
    crate::util::encoding::guid(&b)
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
    /// Creates a new Quazal Auth (`is_auth = true`) or Secure UDP endpoint.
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
        if self.peers.len() < MAX_PEERS {
            return self.peers.entry(addr).or_insert_with(|| {
                self.peer_order.push_back(addr);
                PeerState::new()
            });
        }
        if !self.peers.contains_key(&addr) {
            while self.peers.len() >= MAX_PEERS {
                if let Some(old) = self.peer_order.pop_front() {
                    self.peers.remove(&old);
                } else {
                    break;
                }
            }
            self.peer_order.push_back(addr);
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
                // Check if the CONNECT payload contains a server-issued session ticket to rotate RC4.
                if let Some((tpid, key)) = valid_session_ticket(&pkt.payload) {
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

#[path = "quazal_classic.rs"]
pub(crate) mod classic;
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
    let mut classic = classic::Classic::default();
    let builder = std::thread::Builder::new().name(name.into());
    if let Err(e) = builder.spawn(move || {
        let mut buf = [0u8; prudp::MAX_PACKET_SIZE];
        loop {
            if !is_auth && let Some((to, packets)) = classic.message() {
                for packet in packets {
                    let _ = sock.send_to(&packet, to);
                }
            }
            let (n, peer) = match sock.recv_from(&mut buf) {
                Ok(r) => r,
                Err(e) => {
                    if !matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock
                            | std::io::ErrorKind::TimedOut
                            | std::io::ErrorKind::Interrupted
                    ) {
                        std::thread::sleep(Duration::from_millis(15));
                    }
                    continue;
                }
            };
            let replies = classic
                .handle(&mut endpoint, &buf[..n], peer)
                .unwrap_or_else(|| endpoint.handle_datagram(&buf[..n], peer));
            super::packet_trace::datagram(is_auth, &buf[..n], replies.len());
            for reply in replies {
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
pub(super) fn store_session_key_for_test(pid: u32, key: [u8; 16]) {
    store().lock().store_session_key(pid, key);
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
                    s.record_search_result(
                        search,
                        now,
                        results,
                        STALE_SEARCH_AGE,
                        MAX_PENDING_SEARCHES,
                    );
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
                Event::Invite { from, connect, .. } => super::invites::arrived(from, &connect),
                _ => {}
            }
        }
        crate::net::wait_events(Front::Ubisoft, Duration::from_millis(50));
    }
}
