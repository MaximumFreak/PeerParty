//! Opt-in zero-knowledge UDP relay for peers behind symmetric NAT or CGNAT.
//!
//! The relay never sees room codes, identity keys, or plaintext: it only routes
//! already-encrypted `inet::session` datagrams between opaque 16-byte tokens scoped
//! to an opaque 16-byte `room_tag`. Registration requires a stateless cookie challenge
//! (anti-amplification & anti-spoofing), and forwarding requires an active registration
//! from the sender's address.

use std::collections::{HashMap, HashSet};
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::crypto;
use crate::id::PeerId;
use crate::inet::public::{RateLimit, limit_key};
use crate::own;

/// Magic prefix (`"PR"`) identifying PeerParty relay datagrams.
pub const RELAY_MAGIC: [u8; 2] = [0x50, 0x52]; // "PR"
/// Relay wire protocol version.
pub const RELAY_VER: u8 = 1;
/// Default UDP port for standalone relay servers.
pub const DEFAULT_PORT: u16 = 3479;
/// Byte length of the common relay header (`[magic(2), ver(1), op(1)]`).
pub const HEAD_LEN: usize = 4; // [magic(2), ver(1), op(1)]

/// Opcode: request a stateless anti-spoofing cookie.
pub const OP_CHALLENGE_REQ: u8 = 1;
/// Opcode: server reply carrying the stateless cookie.
pub const OP_CHALLENGE_ACK: u8 = 2;
/// Opcode: register a peer routing token under a room tag.
pub const OP_REGISTER: u8 = 3;
/// Opcode: server confirmation of registration.
pub const OP_REGISTERED: u8 = 4;
/// Opcode: forward an encrypted payload to another registered peer token.
pub const OP_FORWARD: u8 = 5;
/// Opcode: request active peer tokens in the same room tag.
pub const OP_LIST: u8 = 6;
/// Opcode: server reply listing active peer tokens.
pub const OP_PEERS: u8 = 7;

/// Minimum `ChallengeReq` size: padded to exceed `ChallengeAck` (28 bytes) so an
/// unauthenticated request can never amplify traffic.
pub const CHALLENGE_REQ_LEN: usize = 32;
/// Exact byte length of a `ChallengeAck` packet.
pub const CHALLENGE_ACK_LEN: usize = HEAD_LEN + 8 + 16; // 28
/// Exact byte length of a `Register` packet.
pub const REGISTER_LEN: usize = HEAD_LEN + 16 + 16 + 8 + 16; // 60
/// Exact byte length of a `Registered` packet.
pub const REGISTERED_LEN: usize = HEAD_LEN + 8; // 12
/// Header length preceding the encrypted payload in a `Forward` packet.
pub const FORWARD_HEAD_LEN: usize = HEAD_LEN + 16 + 16 + 16; // 52
/// Exact byte length of a `List` packet.
pub const LIST_LEN: usize = HEAD_LEN + 16 + 16; // 36

/// Maximum total byte size accepted for any relay UDP datagram.
pub const MAX_RELAY_PACKET: usize = 1500;
/// Maximum encrypted payload size inside a `Forward` packet.
pub const MAX_RELAY_PAYLOAD: usize = MAX_RELAY_PACKET - FORWARD_HEAD_LEN;
/// Maximum concurrent registrations retained by a relay server.
pub const MAX_REGISTRATIONS: usize = 1024;
/// Maximum active registrations allowed per source IP (or IPv6 `/64`).
pub const MAX_PER_IP: usize = 16;
/// Maximum peer tokens returned in a single `Peers` reply.
pub const MAX_PEERS_LIST: usize = 32;
/// How long an idle relay registration remains valid before expiring.
pub const REG_TTL: Duration = Duration::from_secs(120);
/// Minimum interval between full expiry sweeps of the registration table.
const SWEEP_INTERVAL: Duration = Duration::from_secs(1);
/// Maximum datagrams drained per `RelayServer::step` wake during bursts.
const RECV_BATCH: usize = super::dispatch::RECV_BATCH;
/// Validity lifetime of issued challenge cookies.
pub const CHALLENGE_TTL: Duration = Duration::from_secs(10);

/// Checks whether a UDP datagram starts with the PeerParty relay header.
pub fn is_relay(d: &[u8]) -> bool {
    d.len() >= HEAD_LEN
        && matches!(d, [m0, m1, v, ..] if *m0 == RELAY_MAGIC[0] && *m1 == RELAY_MAGIC[1] && *v == RELAY_VER)
}

/// Derives the opaque 16-byte room tag sent to the relay (never reveals `room_id`).
pub fn room_tag(init_key: &[u8; 32], room_id: &[u8; 8]) -> [u8; 16] {
    crypto::mac16(init_key, &[b"peerparty-relay-room", room_id])
}

/// Derives this peer's opaque 16-byte routing token inside a room.
pub fn peer_token(init_key: &[u8; 32], id: &PeerId) -> [u8; 16] {
    crypto::mac16(init_key, &[b"peerparty-relay-peer", &id.0])
}

/// Maps a 16-byte peer routing token to a non-routable Class E synthetic `SocketAddr`
/// (`240.x.y.z:port`) so relayed sessions fit cleanly into `Shared::sessions`.
pub fn synthetic_addr(token: &[u8; 16]) -> SocketAddr {
    let [a, b, c, p0, p1, ..] = *token;
    let port = u16::from_le_bytes([p0, p1]).max(1);
    SocketAddr::from((Ipv4Addr::new(240, a, b, c), port))
}

/// Decoded zero-knowledge relay protocol frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Frame<'a> {
    /// Request for a stateless anti-spoofing cookie.
    ChallengeReq {
        /// Client-chosen nonce echoed in `ChallengeAck`.
        nonce: [u8; 8],
    },
    /// Server reply carrying a stateless cookie.
    ChallengeAck {
        /// Echoed client nonce.
        nonce: [u8; 8],
        /// Stateless cookie bound to the client address and nonce.
        cookie: [u8; 16],
    },
    /// Register a peer routing token under a room tag.
    Register {
        /// Opaque room identifier tag.
        room_tag: [u8; 16],
        /// Opaque sender peer routing token.
        token: [u8; 16],
        /// Client nonce echoed in `Registered`.
        nonce: [u8; 8],
        /// Valid cookie from a prior `ChallengeAck`.
        cookie: [u8; 16],
    },
    /// Server confirmation of a successful registration.
    Registered {
        /// Echoed client nonce.
        nonce: [u8; 8],
    },
    /// Forward an encrypted payload between two registered peer tokens.
    Forward {
        /// Opaque room identifier tag.
        room_tag: [u8; 16],
        /// Sender peer routing token.
        src: [u8; 16],
        /// Recipient peer routing token.
        dst: [u8; 16],
        /// Opaque encrypted tunnel payload.
        payload: &'a [u8],
    },
    /// Request active peer routing tokens in the same room tag.
    List {
        /// Opaque room identifier tag.
        room_tag: [u8; 16],
        /// Requester's registered peer routing token.
        token: [u8; 16],
    },
    /// Server reply containing active peer routing tokens in the room.
    Peers {
        /// Active peer routing tokens excluding the requester.
        tokens: Vec<[u8; 16]>,
    },
}

/// Decodes a relay protocol frame from a raw UDP datagram.
pub fn decode(d: &[u8]) -> Option<Frame<'_>> {
    if !is_relay(d) || d.len() > MAX_RELAY_PACKET {
        return None;
    }
    let op = *d.get(3)?;
    match op {
        OP_CHALLENGE_REQ => {
            if d.len() < CHALLENGE_REQ_LEN {
                return None;
            }
            Some(Frame::ChallengeReq {
                nonce: d.get(HEAD_LEN..HEAD_LEN + 8)?.try_into().ok()?,
            })
        }
        OP_CHALLENGE_ACK => {
            if d.len() != CHALLENGE_ACK_LEN {
                return None;
            }
            Some(Frame::ChallengeAck {
                nonce: d.get(HEAD_LEN..HEAD_LEN + 8)?.try_into().ok()?,
                cookie: d.get(HEAD_LEN + 8..HEAD_LEN + 24)?.try_into().ok()?,
            })
        }
        OP_REGISTER => {
            if d.len() != REGISTER_LEN {
                return None;
            }
            Some(Frame::Register {
                room_tag: d.get(HEAD_LEN..HEAD_LEN + 16)?.try_into().ok()?,
                token: d.get(HEAD_LEN + 16..HEAD_LEN + 32)?.try_into().ok()?,
                nonce: d.get(HEAD_LEN + 32..HEAD_LEN + 40)?.try_into().ok()?,
                cookie: d.get(HEAD_LEN + 40..HEAD_LEN + 56)?.try_into().ok()?,
            })
        }
        OP_REGISTERED => {
            if d.len() != REGISTERED_LEN {
                return None;
            }
            Some(Frame::Registered {
                nonce: d.get(HEAD_LEN..HEAD_LEN + 8)?.try_into().ok()?,
            })
        }
        OP_FORWARD => {
            if d.len() <= FORWARD_HEAD_LEN {
                return None;
            }
            Some(Frame::Forward {
                room_tag: d.get(HEAD_LEN..HEAD_LEN + 16)?.try_into().ok()?,
                src: d.get(HEAD_LEN + 16..HEAD_LEN + 32)?.try_into().ok()?,
                dst: d.get(HEAD_LEN + 32..HEAD_LEN + 48)?.try_into().ok()?,
                payload: d.get(FORWARD_HEAD_LEN..)?,
            })
        }
        OP_LIST => {
            if d.len() != LIST_LEN {
                return None;
            }
            Some(Frame::List {
                room_tag: d.get(HEAD_LEN..HEAD_LEN + 16)?.try_into().ok()?,
                token: d.get(HEAD_LEN + 16..HEAD_LEN + 32)?.try_into().ok()?,
            })
        }
        OP_PEERS => {
            let count = *d.get(HEAD_LEN)? as usize;
            if count > MAX_PEERS_LIST || d.len() != HEAD_LEN + 1 + count * 16 {
                return None;
            }
            let mut tokens = Vec::with_capacity(count);
            for c in d.get(HEAD_LEN + 1..)?.as_chunks::<16>().0 {
                tokens.push(*c);
            }
            Some(Frame::Peers { tokens })
        }
        _ => None,
    }
}

/// Encodes a padded `ChallengeReq` packet carrying `nonce`.
pub fn encode_challenge_req(nonce: &[u8; 8]) -> [u8; CHALLENGE_REQ_LEN] {
    let mut b = [0u8; CHALLENGE_REQ_LEN];
    let [m0, m1] = RELAY_MAGIC;
    if let Some(hdr) = b.get_mut(..HEAD_LEN) {
        hdr.copy_from_slice(&[m0, m1, RELAY_VER, OP_CHALLENGE_REQ]);
    }
    if let Some(dst) = b.get_mut(HEAD_LEN..HEAD_LEN + 8) {
        dst.copy_from_slice(nonce);
    }
    b
}

/// Encodes a `ChallengeAck` reply echoing `nonce` with `cookie` into `out`.
pub fn encode_challenge_ack_into(
    nonce: &[u8; 8],
    cookie: &[u8; 16],
    out: &mut [u8],
) -> Option<usize> {
    out.get_mut(..HEAD_LEN)?.copy_from_slice(&[
        RELAY_MAGIC[0],
        RELAY_MAGIC[1],
        RELAY_VER,
        OP_CHALLENGE_ACK,
    ]);
    out.get_mut(HEAD_LEN..HEAD_LEN + 8)?.copy_from_slice(nonce);
    out.get_mut(HEAD_LEN + 8..CHALLENGE_ACK_LEN)?
        .copy_from_slice(cookie);
    Some(CHALLENGE_ACK_LEN)
}

/// Encodes a `ChallengeAck` reply echoing `nonce` with `cookie`.
#[cfg(test)]
pub fn encode_challenge_ack(nonce: &[u8; 8], cookie: &[u8; 16]) -> Vec<u8> {
    let mut b = vec![0u8; CHALLENGE_ACK_LEN];
    let _ = encode_challenge_ack_into(nonce, cookie, &mut b);
    b
}

/// Encodes a `Register` packet for `token` under `room_tag` using `cookie`.
pub fn encode_register(
    room_tag: &[u8; 16],
    token: &[u8; 16],
    nonce: &[u8; 8],
    cookie: &[u8; 16],
) -> [u8; REGISTER_LEN] {
    let mut b = [0u8; REGISTER_LEN];
    let [m0, m1] = RELAY_MAGIC;
    if let Some(hdr) = b.get_mut(..HEAD_LEN) {
        hdr.copy_from_slice(&[m0, m1, RELAY_VER, OP_REGISTER]);
    }
    if let Some(dst) = b.get_mut(HEAD_LEN..HEAD_LEN + 16) {
        dst.copy_from_slice(room_tag);
    }
    if let Some(dst) = b.get_mut(HEAD_LEN + 16..HEAD_LEN + 32) {
        dst.copy_from_slice(token);
    }
    if let Some(dst) = b.get_mut(HEAD_LEN + 32..HEAD_LEN + 40) {
        dst.copy_from_slice(nonce);
    }
    if let Some(dst) = b.get_mut(HEAD_LEN + 40..REGISTER_LEN) {
        dst.copy_from_slice(cookie);
    }
    b
}

/// Encodes a `Registered` confirmation echoing `nonce` into `out`.
pub fn encode_registered_into(nonce: &[u8; 8], out: &mut [u8]) -> Option<usize> {
    out.get_mut(..HEAD_LEN)?.copy_from_slice(&[
        RELAY_MAGIC[0],
        RELAY_MAGIC[1],
        RELAY_VER,
        OP_REGISTERED,
    ]);
    out.get_mut(HEAD_LEN..REGISTERED_LEN)?
        .copy_from_slice(nonce);
    Some(REGISTERED_LEN)
}

/// Encodes a `Registered` confirmation echoing `nonce`.
#[cfg(test)]
pub fn encode_registered(nonce: &[u8; 8]) -> Vec<u8> {
    let mut b = vec![0u8; REGISTERED_LEN];
    let _ = encode_registered_into(nonce, &mut b);
    b
}

/// Writes the 52-byte `Forward` header (`[magic, ver, OP_FORWARD, room_tag, src, dst]`)
/// into the front of `out`.
pub fn encode_forward_header_into(
    room_tag: &[u8; 16],
    src: &[u8; 16],
    dst: &[u8; 16],
    out: &mut [u8],
) -> Option<()> {
    let [m0, m1] = RELAY_MAGIC;
    out.get_mut(..HEAD_LEN)?
        .copy_from_slice(&[m0, m1, RELAY_VER, OP_FORWARD]);
    out.get_mut(HEAD_LEN..HEAD_LEN + 16)?
        .copy_from_slice(room_tag);
    out.get_mut(HEAD_LEN + 16..HEAD_LEN + 32)?
        .copy_from_slice(src);
    out.get_mut(HEAD_LEN + 32..FORWARD_HEAD_LEN)?
        .copy_from_slice(dst);
    Some(())
}

/// Encodes a `Forward` packet into `out`, returning the total byte length written.
pub fn encode_forward_into(
    room_tag: &[u8; 16],
    src: &[u8; 16],
    dst: &[u8; 16],
    payload: &[u8],
    out: &mut [u8],
) -> Option<usize> {
    if payload.is_empty() || payload.len() > MAX_RELAY_PAYLOAD {
        return None;
    }
    let total = FORWARD_HEAD_LEN.checked_add(payload.len())?;
    out.get_mut(..HEAD_LEN)?.copy_from_slice(&[
        RELAY_MAGIC[0],
        RELAY_MAGIC[1],
        RELAY_VER,
        OP_FORWARD,
    ]);
    out.get_mut(HEAD_LEN..HEAD_LEN + 16)?
        .copy_from_slice(room_tag);
    out.get_mut(HEAD_LEN + 16..HEAD_LEN + 32)?
        .copy_from_slice(src);
    out.get_mut(HEAD_LEN + 32..FORWARD_HEAD_LEN)?
        .copy_from_slice(dst);
    out.get_mut(FORWARD_HEAD_LEN..total)?
        .copy_from_slice(payload);
    Some(total)
}

/// Encodes a `Forward` packet carrying an opaque encrypted `payload`.
#[cfg(test)]
pub fn encode_forward(
    room_tag: &[u8; 16],
    src: &[u8; 16],
    dst: &[u8; 16],
    payload: &[u8],
) -> Option<Vec<u8>> {
    if payload.is_empty() || payload.len() > MAX_RELAY_PAYLOAD {
        return None;
    }
    let mut b = vec![0u8; FORWARD_HEAD_LEN + payload.len()];
    encode_forward_into(room_tag, src, dst, payload, &mut b)?;
    Some(b)
}

/// Encodes a `List` request for peer tokens sharing `room_tag`.
pub fn encode_list(room_tag: &[u8; 16], token: &[u8; 16]) -> [u8; LIST_LEN] {
    let mut b = [0u8; LIST_LEN];
    let [m0, m1] = RELAY_MAGIC;
    if let Some(hdr) = b.get_mut(..HEAD_LEN) {
        hdr.copy_from_slice(&[m0, m1, RELAY_VER, OP_LIST]);
    }
    if let Some(dst) = b.get_mut(HEAD_LEN..HEAD_LEN + 16) {
        dst.copy_from_slice(room_tag);
    }
    if let Some(dst) = b.get_mut(HEAD_LEN + 16..LIST_LEN) {
        dst.copy_from_slice(token);
    }
    b
}

/// Encodes a `Peers` reply containing up to `MAX_PEERS_LIST` peer tokens into `out`.
pub fn encode_peers_into(tokens: &[[u8; 16]], out: &mut [u8]) -> Option<usize> {
    let count = tokens.len().min(MAX_PEERS_LIST);
    let total = HEAD_LEN + 1 + count * 16;
    out.get_mut(..HEAD_LEN + 1)?.copy_from_slice(&[
        RELAY_MAGIC[0],
        RELAY_MAGIC[1],
        RELAY_VER,
        OP_PEERS,
        count as u8,
    ]);
    let mut off = HEAD_LEN + 1;
    for t in tokens.iter().take(count) {
        out.get_mut(off..off + 16)?.copy_from_slice(t);
        off += 16;
    }
    Some(total)
}

/// Encodes a `Peers` reply containing up to `MAX_PEERS_LIST` peer tokens.
#[cfg(test)]
pub fn encode_peers(tokens: &[[u8; 16]]) -> Vec<u8> {
    let count = tokens.len().min(MAX_PEERS_LIST);
    let mut b = vec![0u8; HEAD_LEN + 1 + count * 16];
    let _ = encode_peers_into(&tokens[..count], &mut b);
    b
}

#[derive(Clone, Debug)]
struct RegEntry {
    addr: SocketAddr,
    ip_key: IpAddr,
    last_seen: Instant,
}

/// Stateful, zero-knowledge UDP relay server.
pub struct RelayServer {
    sock: UdpSocket,
    _own: own::Held,
    cookies: super::CookieJar,
    regs: HashMap<([u8; 16], [u8; 16]), RegEntry>,
    by_room: HashMap<[u8; 16], HashSet<[u8; 16]>>,
    per_ip: HashMap<IpAddr, usize>,
    last_sweep: Instant,
    reply_bytes: Vec<u8>,
    reply_pkts: Vec<(std::ops::Range<usize>, SocketAddr)>,
    batch_bufs: Vec<Vec<u8>>,
    batch: Vec<(usize, usize, SocketAddr)>,
    ctrl_limit: RateLimit,
    fwd_limit: RateLimit,
}

impl RelayServer {
    /// Binds a new zero-knowledge relay server to the UDP address `addr`.
    pub fn bind(addr: SocketAddr) -> io::Result<RelayServer> {
        let sock = UdpSocket::bind(addr)?;
        sock.set_read_timeout(Some(Duration::from_millis(200)))?;
        // Match the internet tunnel socket buffer so relay bursts don't drop on Windows' 64 KiB default.
        crate::sys::udp_buffers(&sock, super::UDP_BUFFERS);
        let port = sock.local_addr()?.port();
        let now = Instant::now();
        Ok(RelayServer {
            sock,
            _own: own::udp(port),
            cookies: super::CookieJar::new(now, CHALLENGE_TTL),
            regs: HashMap::new(),
            by_room: HashMap::new(),
            per_ip: HashMap::new(),
            last_sweep: now,
            reply_bytes: vec![0u8; MAX_RELAY_PACKET * RECV_BATCH],
            reply_pkts: Vec::with_capacity(RECV_BATCH),
            batch_bufs: (0..RECV_BATCH.saturating_sub(1))
                .map(|_| vec![0u8; 2048])
                .collect(),
            batch: Vec::with_capacity(RECV_BATCH.saturating_sub(1)),
            ctrl_limit: RateLimit::new(32.0, 8.0),
            fwd_limit: RateLimit::new(512.0, 256.0),
        })
    }

    /// Returns the local UDP socket address this relay is bound to.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.sock.local_addr()
    }

    fn remove_from_indices(
        by_room: &mut HashMap<[u8; 16], HashSet<[u8; 16]>>,
        per_ip: &mut HashMap<IpAddr, usize>,
        room_tag: [u8; 16],
        token: [u8; 16],
        ip_key: IpAddr,
    ) {
        if let Some(members) = by_room.get_mut(&room_tag) {
            members.remove(&token);
            if members.is_empty() {
                by_room.remove(&room_tag);
            }
        }
        if let Some(count) = per_ip.get_mut(&ip_key) {
            if *count <= 1 {
                per_ip.remove(&ip_key);
            } else {
                *count -= 1;
            }
        }
    }

    fn remove_reg(&mut self, key: ([u8; 16], [u8; 16])) -> bool {
        if let Some(entry) = self.regs.remove(&key) {
            Self::remove_from_indices(
                &mut self.by_room,
                &mut self.per_ip,
                key.0,
                key.1,
                entry.ip_key,
            );
            true
        } else {
            false
        }
    }

    fn insert_reg(
        &mut self,
        key: ([u8; 16], [u8; 16]),
        addr: SocketAddr,
        ip_key: IpAddr,
        now: Instant,
    ) {
        debug_assert!(!self.regs.contains_key(&key));
        self.regs.insert(
            key,
            RegEntry {
                addr,
                ip_key,
                last_seen: now,
            },
        );
        self.by_room.entry(key.0).or_default().insert(key.1);
        *self.per_ip.entry(ip_key).or_insert(0) += 1;
    }

    fn sweep_expired(&mut self, now: Instant) {
        self.last_sweep = now;
        let by_room = &mut self.by_room;
        let per_ip = &mut self.per_ip;
        self.regs.retain(|&(room_tag, token), entry| {
            if now.duration_since(entry.last_seen) < REG_TTL {
                true
            } else {
                Self::remove_from_indices(by_room, per_ip, room_tag, token, entry.ip_key);
                false
            }
        });
    }

    fn maybe_sweep(&mut self, now: Instant) {
        if now.duration_since(self.last_sweep) >= SWEEP_INTERVAL {
            self.sweep_expired(now);
        }
    }

    /// Processes a single incoming datagram, encoding any reply directly into `out_buf`
    /// to avoid per-packet heap allocations on the hot path.
    pub fn handle_packet_into(
        &mut self,
        from: SocketAddr,
        d: &[u8],
        now: Instant,
        out_buf: &mut [u8],
    ) -> Option<(SocketAddr, usize)> {
        let frame = decode(d)?;
        self.maybe_sweep(now);
        match frame {
            Frame::ChallengeReq { nonce } => {
                if !self.ctrl_limit.allow(from.ip(), now) {
                    return None;
                }
                let cookie = self.cookies.make(from, &nonce, now);
                let len = encode_challenge_ack_into(&nonce, &cookie, out_buf)?;
                Some((from, len))
            }
            Frame::Register {
                room_tag,
                token,
                nonce,
                cookie,
            } => {
                if !self.ctrl_limit.allow(from.ip(), now)
                    || !self.cookies.verify(from, &nonce, &cookie, now)
                {
                    return None;
                }
                let key = (room_tag, token);
                if let Some(existing) = self.regs.get_mut(&key)
                    && now.duration_since(existing.last_seen) < REG_TTL
                {
                    // Reject cross-IP takeover of an active registration (which would
                    // also bypass MAX_PER_IP). Same-IP port changes (NAT rebind) are allowed.
                    if existing.addr.ip() != from.ip() {
                        return None;
                    }
                    existing.addr = from;
                    existing.last_seen = now;
                    let len = encode_registered_into(&nonce, out_buf)?;
                    return Some((from, len));
                }
                // Lazily clean up any expired entry under this key before inserting.
                self.remove_reg(key);

                if self.regs.len() >= MAX_REGISTRATIONS {
                    if now > self.last_sweep {
                        self.sweep_expired(now);
                    }
                    if self.regs.len() >= MAX_REGISTRATIONS {
                        return None;
                    }
                }
                let from_key = limit_key(from.ip());
                if self.per_ip.get(&from_key).copied().unwrap_or(0) >= MAX_PER_IP {
                    if now > self.last_sweep {
                        self.sweep_expired(now);
                    }
                    if self.per_ip.get(&from_key).copied().unwrap_or(0) >= MAX_PER_IP {
                        return None;
                    }
                }
                self.insert_reg(key, from, from_key, now);
                let len = encode_registered_into(&nonce, out_buf)?;
                Some((from, len))
            }
            Frame::List { room_tag, token } => {
                if !self.ctrl_limit.allow(from.ip(), now) {
                    return None;
                }
                let key = (room_tag, token);
                let entry = self.regs.get_mut(&key)?;
                if now.duration_since(entry.last_seen) >= REG_TTL {
                    self.remove_reg(key);
                    return None;
                }
                if entry.addr != from {
                    return None;
                }
                entry.last_seen = now;
                let mut peers = [[0u8; 16]; MAX_PEERS_LIST];
                let mut peer_count = 0usize;
                let mut expired = Vec::new();
                if let Some(members) = self.by_room.get(&room_tag) {
                    for &member in members {
                        if member == token {
                            continue;
                        }
                        if let Some(m_entry) = self.regs.get(&(room_tag, member)) {
                            if now.duration_since(m_entry.last_seen) < REG_TTL {
                                if let Some(slot) = peers.get_mut(peer_count) {
                                    *slot = member;
                                    peer_count += 1;
                                }
                                if peer_count == MAX_PEERS_LIST {
                                    break;
                                }
                            } else {
                                expired.push(member);
                            }
                        } else {
                            expired.push(member);
                        }
                    }
                }
                for dead in expired {
                    if !self.remove_reg((room_tag, dead))
                        && let Some(members) = self.by_room.get_mut(&room_tag)
                    {
                        members.remove(&dead);
                        if members.is_empty() {
                            self.by_room.remove(&room_tag);
                        }
                    }
                }
                let len = encode_peers_into(peers.get(..peer_count)?, out_buf)?;
                Some((from, len))
            }
            Frame::Forward {
                room_tag,
                src,
                dst,
                payload,
            } => {
                let dst_addr =
                    self.validate_forward(from, room_tag, src, dst, payload.len(), now)?;
                let len = encode_forward_into(&room_tag, &src, &dst, payload, out_buf)?;
                Some((dst_addr, len))
            }
            _ => None,
        }
    }

    fn validate_forward(
        &mut self,
        from: SocketAddr,
        room_tag: [u8; 16],
        src: [u8; 16],
        dst: [u8; 16],
        payload_len: usize,
        now: Instant,
    ) -> Option<SocketAddr> {
        if payload_len == 0 || payload_len > MAX_RELAY_PAYLOAD {
            return None;
        }
        if !self.fwd_limit.allow(from.ip(), now) {
            return None;
        }
        let src_key = (room_tag, src);
        if src == dst {
            let src_entry = self.regs.get_mut(&src_key)?;
            if now.duration_since(src_entry.last_seen) >= REG_TTL {
                self.remove_reg(src_key);
                return None;
            }
            if src_entry.addr != from {
                return None;
            }
            src_entry.last_seen = now;
            return Some(from);
        }
        let dst_key = (room_tag, dst);
        let dst_addr = match self.regs.get(&dst_key) {
            Some(dst_entry) if now.duration_since(dst_entry.last_seen) < REG_TTL => dst_entry.addr,
            Some(_) => {
                self.remove_reg(dst_key);
                return None;
            }
            None => return None,
        };
        let src_entry = self.regs.get_mut(&src_key)?;
        if now.duration_since(src_entry.last_seen) >= REG_TTL {
            self.remove_reg(src_key);
            return None;
        }
        if src_entry.addr != from {
            return None;
        }
        src_entry.last_seen = now;
        Some(dst_addr)
    }

    /// Processes a single incoming datagram and returns any reply packets to send.
    pub fn handle_packet(
        &mut self,
        from: SocketAddr,
        d: &[u8],
        now: Instant,
    ) -> Vec<(SocketAddr, Vec<u8>)> {
        let mut out_buf = [0u8; MAX_RELAY_PACKET];
        match self.handle_packet_into(from, d, now, &mut out_buf) {
            Some((to, len)) => out_buf
                .get(..len)
                .map(|pkt| vec![(to, pkt.to_vec())])
                .unwrap_or_default(),
            None => Vec::new(),
        }
    }

    /// Receives up to `RECV_BATCH` datagrams from the relay socket (draining queued
    /// packets without blocking) and sends any replies.
    pub fn step(&mut self, buf: &mut [u8]) {
        let Ok((n, from)) = self.sock.recv_from(buf) else {
            return;
        };
        let mut reply_bytes = std::mem::take(&mut self.reply_bytes);
        let mut reply_pkts = std::mem::take(&mut self.reply_pkts);
        let mut batch_bufs = std::mem::take(&mut self.batch_bufs);
        let mut batch = std::mem::take(&mut self.batch);
        batch.clear();
        reply_pkts.clear();
        crate::sys::recv_batch_nonblocking(&self.sock, &mut batch_bufs, 0, &mut batch);
        let now = Instant::now();
        let dummy = SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0));
        let mut fwd_send: [(&[u8], SocketAddr); RECV_BATCH] = [(&[], dummy); RECV_BATCH];
        let mut fwd_count = 0usize;
        let mut off = 0usize;
        if let Some(pkt) = buf.get(..n) {
            if let Some(Frame::Forward {
                room_tag,
                src,
                dst,
                payload,
            }) = decode(pkt)
            {
                self.maybe_sweep(now);
                if let Some(to) =
                    self.validate_forward(from, room_tag, src, dst, payload.len(), now)
                    && let Some(slot) = fwd_send.get_mut(fwd_count)
                {
                    *slot = (pkt, to);
                    fwd_count += 1;
                }
            } else if let Some(out) = reply_bytes.get_mut(off..off + MAX_RELAY_PACKET)
                && let Some((to, len)) = self.handle_packet_into(from, pkt, now, out)
            {
                reply_pkts.push((off..off + len, to));
                off += len;
            }
        }
        for &(idx, pkt_len, pkt_from) in &batch {
            let Some(pkt) = batch_bufs.get(idx).and_then(|b| b.get(..pkt_len)) else {
                continue;
            };
            if let Some(Frame::Forward {
                room_tag,
                src,
                dst,
                payload,
            }) = decode(pkt)
            {
                self.maybe_sweep(now);
                if let Some(to) =
                    self.validate_forward(pkt_from, room_tag, src, dst, payload.len(), now)
                {
                    if fwd_count == RECV_BATCH {
                        crate::sys::send_batch(&self.sock, &fwd_send);
                        fwd_count = 0;
                    }
                    if let Some(slot) = fwd_send.get_mut(fwd_count) {
                        *slot = (pkt, to);
                        fwd_count += 1;
                    }
                }
            } else if let Some(out) = reply_bytes.get_mut(off..off + MAX_RELAY_PACKET)
                && let Some((to, len)) = self.handle_packet_into(pkt_from, pkt, now, out)
            {
                reply_pkts.push((off..off + len, to));
                off += len;
            }
        }
        if fwd_count > 0
            && let Some(slice) = fwd_send.get(..fwd_count)
        {
            crate::sys::send_batch(&self.sock, slice);
        }
        if !reply_pkts.is_empty() {
            let mut send_items: [(&[u8], SocketAddr); RECV_BATCH] = [(&[], dummy); RECV_BATCH];
            for chunk in reply_pkts.chunks(RECV_BATCH) {
                let mut count = 0usize;
                for (dst_slot, (range, dst)) in send_items.iter_mut().zip(chunk.iter()) {
                    if let Some(slice) = reply_bytes.get(range.clone()) {
                        *dst_slot = (slice, *dst);
                        count += 1;
                    }
                }
                if let Some(slice) = send_items.get(..count) {
                    crate::sys::send_batch(&self.sock, slice);
                }
            }
        }
        self.reply_bytes = reply_bytes;
        self.reply_pkts = reply_pkts;
        self.batch_bufs = batch_bufs;
        self.batch = batch;
    }

    /// Runs the relay receive/reply loop until `stop` becomes `true`.
    pub fn run(&mut self, stop: &AtomicBool) {
        let mut buf = vec![0u8; 2048];
        while !stop.load(Ordering::Relaxed) {
            self.step(&mut buf);
        }
    }
}

/// Runs a blocking relay server on `bind` until the process exits.
pub fn serve(bind: SocketAddr) -> io::Result<()> {
    let mut srv = RelayServer::bind(bind)?;
    let addr = srv.local_addr()?;
    eprintln!(
        "peerparty: relay server listening on {addr} (UDP; zero-knowledge encrypted forwarding)"
    );
    let stop = AtomicBool::new(false);
    srv.run(&stop);
    Ok(())
}

#[cfg(test)]
mod tests;
