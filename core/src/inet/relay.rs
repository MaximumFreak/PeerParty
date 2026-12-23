//! Opt-in zero-knowledge UDP relay for peers behind symmetric NAT or CGNAT.
//!
//! The relay never sees room codes, identity keys, or plaintext: it only routes
//! already-encrypted `inet::session` datagrams between opaque 16-byte tokens scoped
//! to an opaque 16-byte `room_tag`. Registration requires a stateless cookie challenge
//! (anti-amplification & anti-spoofing), and forwarding requires an active registration
//! from the sender's address.

use std::collections::HashMap;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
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
/// Validity lifetime of issued challenge cookies.
pub const CHALLENGE_TTL: Duration = Duration::from_secs(10);

/// Checks whether a UDP datagram starts with the PeerParty relay header.
pub fn is_relay(d: &[u8]) -> bool {
    d.len() >= HEAD_LEN && d[0] == RELAY_MAGIC[0] && d[1] == RELAY_MAGIC[1] && d[2] == RELAY_VER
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
    let port = u16::from_le_bytes([token[3], token[4]]).max(1);
    SocketAddr::from((Ipv4Addr::new(240, token[0], token[1], token[2]), port))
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
    match d[3] {
        OP_CHALLENGE_REQ => {
            if d.len() < CHALLENGE_REQ_LEN {
                return None;
            }
            Some(Frame::ChallengeReq {
                nonce: d[HEAD_LEN..HEAD_LEN + 8].try_into().ok()?,
            })
        }
        OP_CHALLENGE_ACK => {
            if d.len() != CHALLENGE_ACK_LEN {
                return None;
            }
            Some(Frame::ChallengeAck {
                nonce: d[HEAD_LEN..HEAD_LEN + 8].try_into().ok()?,
                cookie: d[HEAD_LEN + 8..HEAD_LEN + 24].try_into().ok()?,
            })
        }
        OP_REGISTER => {
            if d.len() != REGISTER_LEN {
                return None;
            }
            Some(Frame::Register {
                room_tag: d[HEAD_LEN..HEAD_LEN + 16].try_into().ok()?,
                token: d[HEAD_LEN + 16..HEAD_LEN + 32].try_into().ok()?,
                nonce: d[HEAD_LEN + 32..HEAD_LEN + 40].try_into().ok()?,
                cookie: d[HEAD_LEN + 40..HEAD_LEN + 56].try_into().ok()?,
            })
        }
        OP_REGISTERED => {
            if d.len() != REGISTERED_LEN {
                return None;
            }
            Some(Frame::Registered {
                nonce: d[HEAD_LEN..HEAD_LEN + 8].try_into().ok()?,
            })
        }
        OP_FORWARD => {
            if d.len() <= FORWARD_HEAD_LEN {
                return None;
            }
            Some(Frame::Forward {
                room_tag: d[HEAD_LEN..HEAD_LEN + 16].try_into().ok()?,
                src: d[HEAD_LEN + 16..HEAD_LEN + 32].try_into().ok()?,
                dst: d[HEAD_LEN + 32..HEAD_LEN + 48].try_into().ok()?,
                payload: &d[FORWARD_HEAD_LEN..],
            })
        }
        OP_LIST => {
            if d.len() != LIST_LEN {
                return None;
            }
            Some(Frame::List {
                room_tag: d[HEAD_LEN..HEAD_LEN + 16].try_into().ok()?,
                token: d[HEAD_LEN + 16..HEAD_LEN + 32].try_into().ok()?,
            })
        }
        OP_PEERS => {
            let count = *d.get(HEAD_LEN)? as usize;
            if count > MAX_PEERS_LIST || d.len() != HEAD_LEN + 1 + count * 16 {
                return None;
            }
            let mut tokens = Vec::with_capacity(count);
            for c in d[HEAD_LEN + 1..].as_chunks::<16>().0 {
                tokens.push(*c);
            }
            Some(Frame::Peers { tokens })
        }
        _ => None,
    }
}

/// Encodes a padded `ChallengeReq` packet carrying `nonce`.
pub fn encode_challenge_req(nonce: &[u8; 8]) -> Vec<u8> {
    let mut b = vec![0u8; CHALLENGE_REQ_LEN];
    b[0] = RELAY_MAGIC[0];
    b[1] = RELAY_MAGIC[1];
    b[2] = RELAY_VER;
    b[3] = OP_CHALLENGE_REQ;
    b[HEAD_LEN..HEAD_LEN + 8].copy_from_slice(nonce);
    b
}

/// Encodes a `ChallengeAck` reply echoing `nonce` with `cookie`.
pub fn encode_challenge_ack(nonce: &[u8; 8], cookie: &[u8; 16]) -> Vec<u8> {
    let mut b = Vec::with_capacity(CHALLENGE_ACK_LEN);
    b.extend_from_slice(&[RELAY_MAGIC[0], RELAY_MAGIC[1], RELAY_VER, OP_CHALLENGE_ACK]);
    b.extend_from_slice(nonce);
    b.extend_from_slice(cookie);
    b
}

/// Encodes a `Register` packet for `token` under `room_tag` using `cookie`.
pub fn encode_register(
    room_tag: &[u8; 16],
    token: &[u8; 16],
    nonce: &[u8; 8],
    cookie: &[u8; 16],
) -> Vec<u8> {
    let mut b = Vec::with_capacity(REGISTER_LEN);
    b.extend_from_slice(&[RELAY_MAGIC[0], RELAY_MAGIC[1], RELAY_VER, OP_REGISTER]);
    b.extend_from_slice(room_tag);
    b.extend_from_slice(token);
    b.extend_from_slice(nonce);
    b.extend_from_slice(cookie);
    b
}

/// Encodes a `Registered` confirmation echoing `nonce`.
pub fn encode_registered(nonce: &[u8; 8]) -> Vec<u8> {
    let mut b = Vec::with_capacity(REGISTERED_LEN);
    b.extend_from_slice(&[RELAY_MAGIC[0], RELAY_MAGIC[1], RELAY_VER, OP_REGISTERED]);
    b.extend_from_slice(nonce);
    b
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
    let total = FORWARD_HEAD_LEN + payload.len();
    if out.len() < total {
        return None;
    }
    out[..HEAD_LEN].copy_from_slice(&[RELAY_MAGIC[0], RELAY_MAGIC[1], RELAY_VER, OP_FORWARD]);
    out[HEAD_LEN..HEAD_LEN + 16].copy_from_slice(room_tag);
    out[HEAD_LEN + 16..HEAD_LEN + 32].copy_from_slice(src);
    out[HEAD_LEN + 32..FORWARD_HEAD_LEN].copy_from_slice(dst);
    out[FORWARD_HEAD_LEN..total].copy_from_slice(payload);
    Some(total)
}

/// Encodes a `Forward` packet carrying an opaque encrypted `payload`.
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
pub fn encode_list(room_tag: &[u8; 16], token: &[u8; 16]) -> Vec<u8> {
    let mut b = Vec::with_capacity(LIST_LEN);
    b.extend_from_slice(&[RELAY_MAGIC[0], RELAY_MAGIC[1], RELAY_VER, OP_LIST]);
    b.extend_from_slice(room_tag);
    b.extend_from_slice(token);
    b
}

/// Encodes a `Peers` reply containing up to `MAX_PEERS_LIST` peer tokens.
pub fn encode_peers(tokens: &[[u8; 16]]) -> Vec<u8> {
    let count = tokens.len().min(MAX_PEERS_LIST);
    let mut b = Vec::with_capacity(HEAD_LEN + 1 + count * 16);
    b.extend_from_slice(&[
        RELAY_MAGIC[0],
        RELAY_MAGIC[1],
        RELAY_VER,
        OP_PEERS,
        count as u8,
    ]);
    for t in &tokens[..count] {
        b.extend_from_slice(t);
    }
    b
}

#[derive(Clone, Debug)]
struct RegEntry {
    addr: SocketAddr,
    last_seen: Instant,
}

/// Stateful, zero-knowledge UDP relay server.
pub struct RelayServer {
    sock: UdpSocket,
    _own: own::Held,
    cookies: super::CookieJar,
    regs: HashMap<([u8; 16], [u8; 16]), RegEntry>,
    ctrl_limit: RateLimit,
    fwd_limit: RateLimit,
}

impl RelayServer {
    /// Binds a new zero-knowledge relay server to the UDP address `addr`.
    pub fn bind(addr: SocketAddr) -> io::Result<RelayServer> {
        let sock = UdpSocket::bind(addr)?;
        sock.set_read_timeout(Some(Duration::from_millis(200)))?;
        let port = sock.local_addr()?.port();
        Ok(RelayServer {
            sock,
            _own: own::udp(port),
            cookies: super::CookieJar::new(Instant::now(), CHALLENGE_TTL),
            regs: HashMap::new(),
            ctrl_limit: RateLimit::new(32.0, 8.0),
            fwd_limit: RateLimit::new(512.0, 256.0),
        })
    }

    /// Returns the local UDP socket address this relay is bound to.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.sock.local_addr()
    }

    /// Processes a single incoming datagram and returns any reply packets to send.
    pub fn handle_packet(
        &mut self,
        from: SocketAddr,
        d: &[u8],
        now: Instant,
    ) -> Vec<(SocketAddr, Vec<u8>)> {
        let Some(frame) = decode(d) else {
            return Vec::new();
        };
        self.regs
            .retain(|_, e| now.duration_since(e.last_seen) < REG_TTL);
        let mut out = Vec::new();
        match frame {
            Frame::ChallengeReq { nonce } => {
                if !self.ctrl_limit.allow(from.ip(), now) {
                    return out;
                }
                let cookie = self.cookies.make(from, &nonce, now);
                out.push((from, encode_challenge_ack(&nonce, &cookie)));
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
                    return out;
                }
                let key = (room_tag, token);
                if let Some(existing) = self.regs.get(&key) {
                    // Reject cross-IP takeover of an active registration (which would
                    // also bypass MAX_PER_IP). Same-IP port changes (NAT rebind) are allowed.
                    if existing.addr.ip() != from.ip() {
                        return out;
                    }
                } else {
                    if self.regs.len() >= MAX_REGISTRATIONS {
                        return out;
                    }
                    let from_key = limit_key(from.ip());
                    let per_ip = self
                        .regs
                        .values()
                        .filter(|e| limit_key(e.addr.ip()) == from_key)
                        .count();
                    if per_ip >= MAX_PER_IP {
                        return out;
                    }
                }
                self.regs.insert(
                    key,
                    RegEntry {
                        addr: from,
                        last_seen: now,
                    },
                );
                out.push((from, encode_registered(&nonce)));
            }
            Frame::List { room_tag, token } => {
                if !self.ctrl_limit.allow(from.ip(), now) {
                    return out;
                }
                let Some(entry) = self.regs.get_mut(&(room_tag, token)) else {
                    return out;
                };
                if entry.addr != from {
                    return out;
                }
                entry.last_seen = now;
                let peers: Vec<[u8; 16]> = self
                    .regs
                    .keys()
                    .filter(|(r, t)| *r == room_tag && *t != token)
                    .map(|(_, t)| *t)
                    .take(MAX_PEERS_LIST)
                    .collect();
                out.push((from, encode_peers(&peers)));
            }
            Frame::Forward {
                room_tag,
                src,
                dst,
                payload,
            } => {
                if !self.fwd_limit.allow(from.ip(), now) {
                    return out;
                }
                let Some(src_entry) = self.regs.get_mut(&(room_tag, src)) else {
                    return out;
                };
                if src_entry.addr != from {
                    return out;
                }
                src_entry.last_seen = now;
                let Some(dst_addr) = self.regs.get(&(room_tag, dst)).map(|e| e.addr) else {
                    return out;
                };
                if let Some(pkt) = encode_forward(&room_tag, &src, &dst, payload) {
                    out.push((dst_addr, pkt));
                }
            }
            _ => {}
        }
        out
    }

    /// Receives up to one datagram from the relay socket and sends any replies.
    pub fn step(&mut self, buf: &mut [u8]) {
        if let Ok((n, from)) = self.sock.recv_from(buf) {
            let replies = self.handle_packet(from, &buf[..n], Instant::now());
            for (to, pkt) in replies {
                let _ = self.sock.send_to(&pkt, to);
            }
        }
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
mod tests {
    use super::*;

    #[test]
    fn relay_frame_round_trip_and_bounds() {
        let r = [1u8; 16];
        let a = [2u8; 16];
        let b = [3u8; 16];
        let n = [4u8; 8];
        let c = [5u8; 16];

        let req = encode_challenge_req(&n);
        let ack = encode_challenge_ack(&n, &c);
        assert!(ack.len() <= req.len(), "no amplification on challenge");
        assert_eq!(decode(&req), Some(Frame::ChallengeReq { nonce: n }));
        assert_eq!(
            decode(&ack),
            Some(Frame::ChallengeAck {
                nonce: n,
                cookie: c
            })
        );

        let reg = encode_register(&r, &a, &n, &c);
        assert_eq!(
            decode(&reg),
            Some(Frame::Register {
                room_tag: r,
                token: a,
                nonce: n,
                cookie: c
            })
        );

        let fwd = encode_forward(&r, &a, &b, b"hello").unwrap();
        assert_eq!(
            decode(&fwd),
            Some(Frame::Forward {
                room_tag: r,
                src: a,
                dst: b,
                payload: b"hello"
            })
        );
        assert!(encode_forward(&r, &a, &b, &[]).is_none());
        assert!(encode_forward(&r, &a, &b, &vec![0u8; MAX_RELAY_PAYLOAD + 1]).is_none());

        let peers = encode_peers(&[a, b]);
        assert_eq!(decode(&peers), Some(Frame::Peers { tokens: vec![a, b] }));
    }

    #[test]
    fn relay_server_requires_cookie_and_forwards_between_peers() {
        let mut srv = RelayServer::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let now = Instant::now();
        let pa: SocketAddr = "198.51.100.10:40001".parse().unwrap();
        let pb: SocketAddr = "203.0.113.20:40002".parse().unwrap();
        let room = [9u8; 16];
        let ta = [0x11; 16];
        let tb = [0x22; 16];

        // Unauthenticated register without valid cookie is ignored.
        let bad_reg = encode_register(&room, &ta, &[1; 8], &[0; 16]);
        assert!(srv.handle_packet(pa, &bad_reg, now).is_empty());

        // Challenge -> Register for A and B.
        let na = [1u8; 8];
        let rep_a = srv.handle_packet(pa, &encode_challenge_req(&na), now);
        assert_eq!(rep_a.len(), 1);
        let Some(Frame::ChallengeAck { cookie: ca, .. }) = decode(&rep_a[0].1) else {
            panic!()
        };
        let reg_a = srv.handle_packet(pa, &encode_register(&room, &ta, &na, &ca), now);
        assert_eq!(decode(&reg_a[0].1), Some(Frame::Registered { nonce: na }));

        let nb = [2u8; 8];
        let rep_b = srv.handle_packet(pb, &encode_challenge_req(&nb), now);
        let Some(Frame::ChallengeAck { cookie: cb, .. }) = decode(&rep_b[0].1) else {
            panic!()
        };
        assert!(
            !srv.handle_packet(pb, &encode_register(&room, &tb, &nb, &cb), now)
                .is_empty()
        );

        // List returns only the other peer's token (no IP addresses).
        let list_a = srv.handle_packet(pa, &encode_list(&room, &ta), now);
        assert_eq!(
            decode(&list_a[0].1),
            Some(Frame::Peers { tokens: vec![tb] })
        );

        // Forwarding from spoofed IP fails.
        let spoof: SocketAddr = "198.51.100.99:40001".parse().unwrap();
        let pkt = encode_forward(&room, &ta, &tb, b"secret-cipher").unwrap();
        assert!(srv.handle_packet(spoof, &pkt, now).is_empty());

        // Forwarding from registered address reaches B.
        let fwd = srv.handle_packet(pa, &pkt, now);
        assert_eq!(fwd.len(), 1);
        assert_eq!(fwd[0].0, pb);
        assert_eq!(
            decode(&fwd[0].1),
            Some(Frame::Forward {
                room_tag: room,
                src: ta,
                dst: tb,
                payload: b"secret-cipher"
            })
        );

        // Idle expiry drops stale entries.
        let later = now + REG_TTL + Duration::from_secs(1);
        assert!(
            srv.handle_packet(pa, &encode_list(&room, &ta), later)
                .is_empty()
        );
    }

    #[test]
    fn relay_server_blocks_cross_ip_takeover_and_allows_same_ip_rebind() {
        let mut srv = RelayServer::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let now = Instant::now();
        let pa: SocketAddr = "198.51.100.10:40001".parse().unwrap();
        let pa_rebind: SocketAddr = "198.51.100.10:40099".parse().unwrap();
        let attacker: SocketAddr = "203.0.113.55:50001".parse().unwrap();
        let room = [7u8; 16];
        let ta = [0x11; 16];

        let register = |srv: &mut RelayServer, from: SocketAddr, nonce: [u8; 8], at: Instant| {
            let rep = srv.handle_packet(from, &encode_challenge_req(&nonce), at);
            let Some(Frame::ChallengeAck { cookie, .. }) = decode(&rep[0].1) else {
                panic!()
            };
            srv.handle_packet(from, &encode_register(&room, &ta, &nonce, &cookie), at)
        };

        assert_eq!(
            decode(&register(&mut srv, pa, [1; 8], now)[0].1),
            Some(Frame::Registered { nonce: [1; 8] })
        );

        // Another IP with a valid cookie cannot hijack an active registration.
        assert!(register(&mut srv, attacker, [2; 8], now).is_empty());
        assert!(
            !srv.handle_packet(pa, &encode_list(&room, &ta), now)
                .is_empty()
        );

        // Same IP on a new port (NAT rebind) can update its own registration.
        assert_eq!(
            decode(&register(&mut srv, pa_rebind, [3; 8], now)[0].1),
            Some(Frame::Registered { nonce: [3; 8] })
        );
        assert!(
            srv.handle_packet(pa, &encode_list(&room, &ta), now)
                .is_empty()
        );
        assert!(
            !srv.handle_packet(pa_rebind, &encode_list(&room, &ta), now)
                .is_empty()
        );

        // Once expired, another IP may register the token.
        let expired = now + REG_TTL + Duration::from_secs(1);
        assert_eq!(
            decode(&register(&mut srv, attacker, [4; 8], expired)[0].1),
            Some(Frame::Registered { nonce: [4; 8] })
        );
    }

    #[test]
    fn two_peers_connect_through_loopback_relay() {
        use std::sync::atomic::AtomicUsize;
        use std::sync::{Arc, Mutex};

        struct TestHost {
            id: PeerId,
            ups: AtomicUsize,
            conns: Mutex<Vec<crate::inet::DirectTunnel>>,
        }
        impl crate::inet::Host for TestHost {
            fn me(&self) -> PeerId {
                self.id
            }
            fn name(&self) -> String {
                "p".into()
            }
            fn game(&self) -> String {
                "test:relay".into()
            }
            fn knows(&self, _: PeerId) -> bool {
                false
            }
            fn attach_tunnel(
                &self,
                tunnel: crate::inet::DirectTunnel,
                _expect: Option<PeerId>,
            ) -> std::io::Result<()> {
                self.conns.lock().unwrap().push(tunnel);
                Ok(())
            }
            fn tunnel_dgram(&self, _: SocketAddr, _: &[u8]) {}
            fn tunnel_up(&self, _: SocketAddr, _: crate::inet::Tunnel) {
                self.ups.fetch_add(1, Ordering::Relaxed);
            }
            fn tunnel_down(&self, _: SocketAddr, _: bool) {}
            fn tunnel_closed(&self, _: SocketAddr) {}
            fn log(&self, _: &str) {}
        }

        let mut srv = RelayServer::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let relay_addr = srv.local_addr().unwrap();
        let stop_srv = Arc::new(AtomicBool::new(false));
        let stop_srv2 = stop_srv.clone();
        let srv_thread = std::thread::spawn(move || {
            srv.run(&stop_srv2);
        });

        let ka = std::sync::Arc::new(crate::inet::public::IdentityKey::generate());
        let kb = std::sync::Arc::new(crate::inet::public::IdentityKey::generate());
        let ha = Arc::new(TestHost {
            id: PeerId::of_key(&ka.public()),
            ups: AtomicUsize::new(0),
            conns: Mutex::new(Vec::new()),
        });
        let hb = Arc::new(TestHost {
            id: PeerId::of_key(&kb.public()),
            ups: AtomicUsize::new(0),
            conns: Mutex::new(Vec::new()),
        });

        let room = crate::inet::RoomCode::generate();
        let mut ca = crate::inet::Config::new(room.clone());
        ca.dht = false;
        ca.stun = Vec::new();
        ca.portmap = false;
        ca.ipv6 = false;
        ca.allow_private = true;
        ca.relay = Some(relay_addr.to_string());
        let mut cb = ca.clone();
        ca.room_key = Some(ka);
        cb.room_key = Some(kb);
        cb.node_cache = None;
        ca.node_cache = None;

        let ia = crate::inet::Inet::start(ca, ha.clone()).unwrap();
        let ib = crate::inet::Inet::start(cb, hb.clone()).unwrap();

        let deadline = Instant::now() + Duration::from_secs(15);
        let mut ok = false;
        while Instant::now() < deadline {
            let sa = ia.status();
            let sb = ib.status();
            if sa.relay_connected
                && sb.relay_connected
                && sa.peers.iter().any(|p| p.connected && p.relayed)
                && sb.peers.iter().any(|p| p.connected && p.relayed)
                && ha.ups.load(Ordering::Relaxed) >= 1
                && hb.ups.load(Ordering::Relaxed) >= 1
            {
                ok = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }

        let sa = ia.status();
        let sb = ib.status();
        ia.stop();
        ib.stop();
        stop_srv.store(true, Ordering::Relaxed);
        let _ = srv_thread.join();
        assert!(
            ok,
            "peers did not establish relayed tunnel within timeout: sa={sa:?} sb={sb:?} ups=({}, {})",
            ha.ups.load(Ordering::Relaxed),
            hb.ups.load(Ordering::Relaxed)
        );
    }

    #[test]
    fn relay_per_ip_limit_groups_ipv6_slash_64() {
        let mut srv = RelayServer::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();
        let mut now = Instant::now();
        let room = [0xAAu8; 16];

        let mut register_from = |srv: &mut RelayServer, ip: &str, tok_byte: u8| -> bool {
            now += Duration::from_millis(500);
            let from: SocketAddr = format!("[{ip}]:40000").parse().unwrap();
            let nonce = [tok_byte; 8];
            let replies = srv.handle_packet(from, &encode_challenge_req(&nonce), now);
            assert_eq!(replies.len(), 1);
            let Some(Frame::ChallengeAck { cookie, .. }) = decode(&replies[0].1) else {
                panic!("expected ChallengeAck");
            };
            let mut token = [0u8; 16];
            token[0] = tok_byte;
            let reg = encode_register(&room, &token, &nonce, &cookie);
            let reg_replies = srv.handle_packet(from, &reg, now);
            reg_replies.len() == 1
                && matches!(decode(&reg_replies[0].1), Some(Frame::Registered { .. }))
        };

        // Fill MAX_PER_IP registrations from distinct addresses in the same IPv6 /64.
        for i in 1..=MAX_PER_IP {
            assert!(
                register_from(&mut srv, &format!("2001:db8:1:2::{i:x}"), i as u8),
                "registration {i} within /64 should succeed"
            );
        }
        // Another address in the same /64 must be refused by MAX_PER_IP.
        assert!(
            !register_from(&mut srv, "2001:db8:1:2::ff", 0xFF),
            "exceeding MAX_PER_IP within the same IPv6 /64 must be refused"
        );
        // A different /64 is still allowed.
        assert!(
            register_from(&mut srv, "2001:db8:1:3::1", 0xFE),
            "a different IPv6 /64 should still be allowed"
        );
    }
}
