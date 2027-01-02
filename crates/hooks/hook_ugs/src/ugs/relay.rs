//! Unity Relay: the allocations API (relay-allocations.services.api.unity.com/v1) and
//! a Relay protocol server in the host's copy.
//!
//! On Unity's service an allocation names a relay server; Unity Transport then binds to
//! it over UDP and relays every packet through it. Here the allocating copy (the host)
//! is the relay: `allocate` starts a UDP socket in its PeerParty and hands out its own
//! address; `joincode` puts the code on the LAN (a lobby in namespace `ugs.relay`
//! holding the relay's port and the host's connection data); `join` finds the code's
//! host on the LAN and hands the joiner an allocation that points at the host's LAN
//! address. Packets go game -> host's PeerParty -> game, one hop on the LAN.
//!
//! The protocol (com.unity.transport 2.x, Runtime/Relay: RelayMessageHeader, Bind,
//! ConnectRequest, Accepted, Relay, Ping, Disconnect, Error; RelayLayer for the client's
//! side) is a 4-byte header (signature 0x72DA little-endian, version 0, type) then:
//! Bind = accept mode, nonce, length 255, connection data (255), HMAC (32);
//! ConnectRequest = from allocation id (16), length 255, the host's connection data;
//! Accepted / Disconnect = from id, to id; Relay = from id, to id, length (big-endian),
//! payload; Ping = from id, sequence; Error = allocation id, code. A client is
//! connected when it gets BindReceived, and to the host when it gets Accepted (from the
//! host's id); the host learns a client from its first Relay packet.
//!
//! Connection data is opaque to clients, so PeerParty writes its own into it: "LBRL",
//! a version, host or joiner, the allocation id and the host's connection limit. The
//! relay reads ids from there. Packets pass only between a joiner and the host it
//! connected to. Allocations list `udp` and `dtls` endpoints, both with `secure: false`:
//! Unity Transport's RelayServerData(allocation, type) and the SDK's
//! AllocationUtils.ToRelayServerData take `isSecure` from the endpoint, so games asking
//! for "dtls" (the Multiplayer SDK's default) run the plain protocol.
//!
//! Keys: every allocation has a random 64-byte key, as Unity's do, and the relay knows
//! only the keys it handed out. The host's copy makes its own allocation; a joiner's
//! copy asks the code's host, over the core's channel `ugs-relay` (`ask_host`), for an
//! allocation on that relay, and the host's copy makes it and answers that player only
//! (one it plays with: `Lan::knows`). So nobody else on the network learns a joiner's
//! key, and allocation ids, which are in every packet, prove nothing. A Bind must carry
//! the HMAC Unity Transport computes with the key (RelayServerData.ComputeBindHMAC:
//! HMAC-SHA256 over the Bind's first 263 bytes, accept mode zeroed): one without it, or
//! for an allocation the relay didn't make, is dropped. An allocation stays with the
//! address that bound it: another address may take it over only with a Bind the relay
//! hasn't seen (a new nonce), or once the old address has said nothing for
//! `REBIND_AFTER`, so a copied Bind moves nothing.
//!
//! A game that makes the relay secure itself (RelayServerData's explicit constructor or
//! UnityTransport.SetRelayServerData with isSecure true) speaks DTLS to it: DTLS 1.2,
//! the allocation id as PSK identity and the allocation's `key` as the PSK (dtls.rs).
//! The same socket answers it: a datagram that starts like a DTLS record opens a DTLS
//! session for its address, the Relay messages inside go through the same `Server`,
//! and whatever goes back to that address is sealed in its session. Plain and DTLS
//! clients can share a host. WebSocket relays (`wss`, WebGL) aren't offered.
//!
//! Design reference (MIT): github.com/abdelfattahradwan/blitz-relay has a host-owned room
//! per code, gone with its host, and a forwarding table per room. It doesn't speak
//! Unity's relay protocol; no code was taken.

use peerparty_core::sync::traced::Mutex;
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use peerparty_core::{Attr, Filter, Lobby, Op, Query, Value};

use crate::log;
use crate::net;
use crate::util::json::Json;

use super::dtls;
use super::error_body;
use crate::util::crypto::random_bytes;
use crate::util::encoding::{base64, hex, random_text};

pub const NS: &str = "ugs.relay";
const MAGIC: &[u8; 4] = b"LBRL";
const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
/// Bound allocations that send nothing for this long are dropped (clients ping).
const IDLE: Duration = Duration::from_secs(120);
/// An allocation belongs to the address that bound it, until that address has said
/// nothing for this long, or a Bind with a nonce the relay hasn't seen comes from
/// elsewhere (a client that came back on another port binds again).
const REBIND_AFTER: Duration = Duration::from_secs(20);
/// A joiner's allocation that is never bound is forgotten after this long.
const UNBOUND_KEY_LIFE: Duration = Duration::from_secs(600);
/// The core channel joiners' copies ask a code's host on, and its two directions.
pub const SOCKET: &str = "ugs-relay";
const CH_ASK: u8 = 1;
const CH_ANSWER: u8 = 2;
/// Allocations bound and DTLS sessions open at once: far more than a game's players,
/// and an end to what datagrams from made-up addresses can have the relay keep.
const MAX_BOUND: usize = 1024;
const MAX_TLS: usize = 256;
const MAX_SEEN_NONCES: usize = 128;

pub const BIND: u8 = 0;
pub const BIND_RECEIVED: u8 = 1;
pub const PING: u8 = 2;
pub const CONNECT_REQUEST: u8 = 3;
pub const ACCEPTED: u8 = 6;
pub const REJECTED: u8 = 8;
pub const DISCONNECT: u8 = 9;
pub const RELAY: u8 = 10;
pub const ERROR: u8 = 12;

/// RelayMessageError codes.
pub const ERR_CLIENT_MISMATCH: u8 = 3;
pub const ERR_NOT_FOUND: u8 = 4;
pub const ERR_NOT_CONNECTED: u8 = 5;
pub const ERR_SELF_CONNECT: u8 = 6;

pub type AllocId = [u8; 16];

pub fn header(kind: u8) -> [u8; 4] {
    let sig = 29402u16.to_le_bytes();
    [sig[0], sig[1], 0, kind]
}

/// PeerParty's connection data for an allocation (255 bytes).
pub fn connection_data(id: &AllocId, host: bool, max: u16) -> Vec<u8> {
    let mut d = Vec::with_capacity(255);
    d.extend_from_slice(MAGIC);
    d.push(1);
    d.push(if host { 0 } else { 1 });
    d.extend_from_slice(id);
    d.extend_from_slice(&max.to_le_bytes());
    d.resize(255, 0);
    d
}

/// (allocation id, is host, connection limit) from PeerParty's connection data.
pub fn parse_connection_data(d: &[u8]) -> Option<(AllocId, bool, u16)> {
    let header = d.get(..4)?;
    let &ver = d.get(4)?;
    if header != MAGIC || ver != 1 {
        return None;
    }
    let &role = d.get(5)?;
    let id: AllocId = d.get(6..22)?.try_into().ok()?;
    let max_bytes: [u8; 2] = d.get(22..24)?.try_into().ok()?;
    Some((id, role == 0, u16::from_le_bytes(max_bytes)))
}

/// A new allocation's key (64 bytes, as Unity's RelayHMACKey).
pub fn new_key() -> Vec<u8> {
    random_bytes(64)
}

/// A Bind's HMAC as Unity Transport computes it (RelayServerData.ComputeBindHMAC): over
/// the message's first 263 bytes (header, accept mode as 0, nonce, length, connection
/// data) with the allocation's key.
pub fn bind_hmac(key: &[u8], bind: &[u8]) -> Option<[u8; 32]> {
    let mut m = [0u8; 263];
    m.copy_from_slice(bind.get(..263)?);
    m[4] = 0;
    Some(crate::util::crypto::hmac_sha256(key, &m))
}

fn format_addr_stack(addr: SocketAddr, buf: &mut [u8; 64]) -> &[u8] {
    use std::io::Write as _;
    let mut cursor = std::io::Cursor::new(buf.as_mut_slice());
    let _ = write!(cursor, "{addr}");
    let n = cursor.position() as usize;
    buf.get(..n).unwrap_or_default()
}

fn id_at(pkt: &[u8], at: usize) -> Option<AllocId> {
    pkt.get(at..at + 16)?.try_into().ok()
}

fn error(id: &AllocId, code: u8) -> Vec<u8> {
    let mut p = header(ERROR).to_vec();
    p.extend_from_slice(id);
    p.push(code);
    p
}

fn pair(kind: u8, from: &AllocId, to: &AllocId) -> Vec<u8> {
    let mut p = header(kind).to_vec();
    p.extend_from_slice(from);
    p.extend_from_slice(to);
    p
}

/// The relay itself, without sockets: packets in, packets out.
pub type SeenNonces = (HashSet<u16>, VecDeque<u16>);
type BoundAlloc = (SocketAddr, Instant, SeenNonces);

#[derive(Default)]
struct Server {
    /// Every allocation this relay made: its key, and when (a joiner's that is never
    /// bound goes after `UNBOUND_KEY_LIFE`).
    keys: HashMap<AllocId, (Vec<u8>, Instant)>,
    /// Where each bound allocation is, when it last spoke, and the recent Bind nonces
    /// that put it there (bounded FIFO so attackers cannot grow it unboundedly).
    bound: HashMap<AllocId, BoundAlloc>,
    /// Host allocations made on this copy, and their connection limits.
    hosts: HashMap<AllocId, u16>,
    /// Joiner -> host, once connected.
    links: HashMap<AllocId, AllocId>,
    /// DTLS sessions, by client address.
    tls: HashMap<SocketAddr, dtls::Session>,
    /// The secret DTLS cookies are made with (made on first use).
    cookie_secret: Vec<u8>,
    /// Earliest expiry deadline across `tls`, `bound`, `hosts`, and `keys` (`None` when empty).
    next_expire: Option<Instant>,
}

impl Server {
    fn note_expire(&mut self, deadline: Instant) {
        self.next_expire = Some(match self.next_expire {
            Some(cur) => cur.min(deadline),
            None => deadline,
        });
    }

    /// A host's allocation on this relay. False when the relay holds too many.
    pub fn add_host(&mut self, id: AllocId, max: u16, key: Vec<u8>, now: Instant) -> bool {
        if self.keys.len() >= MAX_BOUND && !self.keys.contains_key(&id) {
            return false;
        }
        self.hosts.insert(id, max);
        self.keys.insert(id, (key, now));
        self.note_expire(now + UNBOUND_KEY_LIFE);
        true
    }

    /// A joiner's allocation on this relay. False when the relay holds too many.
    pub fn add_client(&mut self, id: AllocId, key: Vec<u8>, now: Instant) -> bool {
        if self.keys.len() >= MAX_BOUND && !self.keys.contains_key(&id) {
            return false;
        }
        self.keys.insert(id, (key, now));
        self.note_expire(now + UNBOUND_KEY_LIFE);
        true
    }

    pub fn clients_of(&self, host: &AllocId) -> usize {
        self.links.values().filter(|h| *h == host).count()
    }

    /// Forgets allocations and DTLS sessions that went quiet. Returns the host
    /// allocations dropped (their join codes go too): one is kept while it is bound, and
    /// for `UNBOUND_KEY_LIFE` after it was made.
    pub fn expire(&mut self, now: Instant) -> Vec<AllocId> {
        if self.next_expire.is_none_or(|t| now < t) {
            return Vec::new();
        }
        self.tls
            .retain(|_, s| now.duration_since(s.last_seen) < IDLE);
        let before = self.bound.len();
        let gone: Vec<AllocId> = self
            .bound
            .iter()
            .filter(|(_, (_, at, _))| now.duration_since(*at) >= IDLE)
            .map(|(id, _)| *id)
            .collect();
        for id in &gone {
            self.bound.remove(id);
            // A joiner gone quiet is gone: its game makes a new allocation to come back.
            if !self.hosts.contains_key(id) {
                self.keys.remove(id);
            }
        }
        let (bound, keys) = (&self.bound, &self.keys);
        let hosts_gone: Vec<AllocId> = self
            .hosts
            .keys()
            .filter(|id| {
                !bound.contains_key(*id)
                    && keys
                        .get(*id)
                        .is_none_or(|(_, made)| now.duration_since(*made) >= UNBOUND_KEY_LIFE)
            })
            .copied()
            .collect();
        for id in &hosts_gone {
            self.hosts.remove(id);
        }
        let (bound, hosts) = (&self.bound, &self.hosts);
        self.keys.retain(|id, (_, made)| {
            hosts.contains_key(id)
                || bound.contains_key(id)
                || now.duration_since(*made) < UNBOUND_KEY_LIFE
        });
        if self.bound.len() != before || !hosts_gone.is_empty() {
            let (bound, hosts) = (&self.bound, &self.hosts);
            self.links
                .retain(|c, h| bound.contains_key(c) && hosts.contains_key(h));
        }
        let mut next: Option<Instant> = None;
        let mut note = |deadline: Instant| {
            next = Some(match next {
                Some(cur) => cur.min(deadline),
                None => deadline,
            });
        };
        for s in self.tls.values() {
            note(s.last_seen + IDLE);
        }
        for (_, at, _) in self.bound.values() {
            note(*at + IDLE);
        }
        for (_, made) in self.keys.values() {
            note(*made + UNBOUND_KEY_LIFE);
        }
        self.next_expire = next;
        hosts_gone
    }

    /// Whether `from` is the address `id` is bound from (which counts as life).
    fn known(&mut self, id: &AllocId, from: SocketAddr, now: Instant) -> bool {
        match self.bound.get_mut(id) {
            Some(b) if b.0 == from => {
                b.1 = now;
                self.note_expire(now + IDLE);
                true
            }
            _ => false,
        }
    }

    /// Whether the two are a joiner and the host it connected to: the only pairs
    /// packets pass between. (Any bound allocation could be sent to before, so a Bind
    /// from a made-up address aimed the relay at it.)
    fn linked(&self, a: &AllocId, b: &AllocId) -> bool {
        self.links.get(a) == Some(b) || self.links.get(b) == Some(a)
    }

    /// Drops any bindings from `addr` (and their links) so closing a DTLS session never
    /// leaves an allocation behind to receive plaintext traffic.
    fn unbind_addr(&mut self, addr: SocketAddr) {
        let before = self.bound.len();
        self.bound.retain(|_, (a, _, _)| *a != addr);
        if self.bound.len() != before {
            let (bound, hosts) = (&self.bound, &self.hosts);
            self.links
                .retain(|c, h| bound.contains_key(c) && hosts.contains_key(h));
        }
    }

    /// One datagram from `from`, plain or DTLS: what to send where.
    pub fn datagram(
        &mut self,
        from: SocketAddr,
        pkt: &[u8],
        now: Instant,
    ) -> Vec<(SocketAddr, Vec<u8>)> {
        let mut out = vec![];
        let from_dtls = dtls::is_dtls(pkt);
        if !from_dtls {
            if self.tls.contains_key(&from) {
                // An address that talks DTLS sends everything sealed: a plain packet from it
                // is someone else's, using its address.
                crate::log_throttled!(3, |n| log!(
                    "ugs relay: a plain packet from {from}, which talks DTLS, dropped n={n}"
                ));
                return out;
            }
            for (to, p) in self.handle(from, pkt, now) {
                match self.tls.get_mut(&to) {
                    // A DTLS client still in its handshake gets nothing in the clear.
                    Some(s) => out.extend(s.seal(&p).map(|p| (to, p))),
                    None => out.push((to, p)),
                }
            }
            return out;
        }
        let msgs = {
            if self.cookie_secret.is_empty() {
                self.cookie_secret = random_bytes(32);
            }
            let mut reconnected = false;
            let may_be_hello = pkt.first() != Some(&dtls::CT_APP) && pkt.get(3..5) == Some(&[0, 0]);
            if let Some(s) = self.tls.get_mut(&from) {
                // Any new ClientHello on an existing session must prove it came from
                // `from` (echo our cookie) before it may replace the session; a
                // ClientHello without a cookie gets a HelloVerifyRequest without
                // touching the live session, and malformed ones are ignored in `s.recv`.
                if may_be_hello {
                    let mut addr_buf = [0u8; 64];
                    let peer = format_addr_stack(from, &mut addr_buf);
                    match dtls::check_hello(&self.cookie_secret, peer, pkt) {
                        dtls::Hello::Verify(hvr) => return vec![(from, hvr)],
                        dtls::Hello::Verified if !s.is_own_hello(pkt) => {
                            log!("ugs relay: DTLS reconnect from {from}");
                            *s = dtls::Session::new(now);
                            reconnected = true;
                        }
                        dtls::Hello::Verified if s.is_open() => return out,
                        dtls::Hello::Verified | dtls::Hello::Other => {}
                    }
                }
            } else {
                if !may_be_hello || self.tls.len() >= MAX_TLS {
                    return out;
                }
                // Nothing is kept for an address until it has echoed its cookie, so
                // datagrams from made-up addresses use up nothing.
                let mut addr_buf = [0u8; 64];
                let peer = format_addr_stack(from, &mut addr_buf);
                match dtls::check_hello(&self.cookie_secret, peer, pkt) {
                    dtls::Hello::Verify(hvr) => return vec![(from, hvr)],
                    dtls::Hello::Other => return out,
                    dtls::Hello::Verified => {}
                }
            }
            if reconnected {
                // Drop prior bindings from this address so a new DTLS session cannot
                // inherit an allocation bound under the previous session.
                self.unbind_addr(from);
            }
            let s = self.tls.entry(from).or_insert_with(|| {
                log!("ugs relay: DTLS handshake from {from}");
                dtls::Session::new(now)
            });
            let keys = &self.keys;
            let r = s.recv(pkt, now, &|identity: &[u8]| {
                let id: AllocId = identity.try_into().ok()?;
                keys.get(&id).map(|(k, _)| k.clone())
            });
            if r.opened {
                log!(
                    "ugs relay: DTLS session with {from} open (allocation {})",
                    hex(&s.identity)
                );
            }
            if let Some(why) = &r.problem {
                log!("ugs relay: DTLS with {from}: {why}");
            }
            if r.closed {
                self.tls.remove(&from);
                self.unbind_addr(from);
            } else {
                self.note_expire(now + IDLE);
            }
            out.extend(r.send.into_iter().map(|p| (from, p)));
            r.data
        };
        for m in msgs {
            for (to, p) in self.handle(from, &m, now) {
                match self.tls.get_mut(&to) {
                    // A DTLS client still in its handshake gets nothing in the clear.
                    Some(s) => out.extend(s.seal(&p).map(|p| (to, p))),
                    None if to == from => {}
                    None => out.push((to, p)),
                }
            }
        }
        out
    }

    /// One Relay message from `from`: what to send where.
    pub fn handle(
        &mut self,
        from: SocketAddr,
        pkt: &[u8],
        now: Instant,
    ) -> Vec<(SocketAddr, Vec<u8>)> {
        let (Some(pkt_hdr), Some(&kind)) = (pkt.get(..3), pkt.get(3)) else {
            return vec![];
        };
        if pkt_hdr != header(0).get(..3).unwrap_or_default() {
            return vec![];
        }
        match kind {
            BIND => {
                let (Some(data), Some(mac)) = (pkt.get(8..8 + 255), pkt.get(263..295)) else {
                    return vec![];
                };
                let Some(nonce_bytes) = pkt.get(5..7).and_then(|b| b.try_into().ok()) else {
                    return vec![];
                };
                let nonce = u16::from_le_bytes(nonce_bytes);
                let Some((id, _, _)) = parse_connection_data(data) else {
                    return vec![(from, error(&[0; 16], ERR_NOT_FOUND))];
                };
                // Not an allocation this relay made, or not signed with its key: the
                // sender doesn't have the key, so nothing is said back.
                let Some((key, _)) = self.keys.get(&id) else {
                    crate::log_throttled!(3, |n| log!(
                        "ugs relay: Bind from {from} for an allocation this relay didn't make, dropped n={n}"
                    ));
                    return vec![];
                };
                if !bind_hmac(key, pkt).is_some_and(|h| dtls::ct_eq(&h, mac)) {
                    crate::log_throttled!(3, |n| log!(
                        "ugs relay: Bind from {from} for {} without its key's HMAC, dropped n={n}",
                        hex(&id)
                    ));
                    return vec![];
                }
                match self.bound.get(&id) {
                    // Someone else's, still there, and this Bind's nonce was already seen.
                    Some((at, seen, (seen_nonces, _)))
                        if *at != from
                            && now.duration_since(*seen) < REBIND_AFTER
                            && seen_nonces.contains(&nonce) =>
                    {
                        return vec![];
                    }
                    Some((at, _, _)) if *at != from => log!(
                        "ugs relay: allocation {} bound again, from {from}",
                        hex(&id)
                    ),
                    Some(_) => {}
                    None if self.bound.len() >= MAX_BOUND => return vec![],
                    None => log!(
                        "ugs relay: allocation {} bound from {from} (Bind HMAC checks out)",
                        hex(&id)
                    ),
                }
                let entry = self
                    .bound
                    .entry(id)
                    .or_insert_with(|| (from, now, (HashSet::new(), VecDeque::new())));
                entry.0 = from;
                entry.1 = now;
                let (nonces, order) = &mut entry.2;
                if nonces.insert(nonce) {
                    order.push_back(nonce);
                    while order.len() > MAX_SEEN_NONCES {
                        if let Some(old) = order.pop_front() {
                            nonces.remove(&old);
                        }
                    }
                }
                self.note_expire(now + IDLE);
                vec![(from, header(BIND_RECEIVED).to_vec())]
            }
            PING => {
                let Some(id) = id_at(pkt, 4) else {
                    return vec![];
                };
                if self.known(&id, from, now) {
                    vec![(from, pkt.to_vec())]
                } else {
                    vec![(from, error(&id, ERR_CLIENT_MISMATCH))]
                }
            }
            CONNECT_REQUEST => {
                let (Some(client), Some(data)) = (id_at(pkt, 4), pkt.get(21..21 + 255)) else {
                    return vec![];
                };
                if !self.known(&client, from, now) {
                    return vec![(from, error(&client, ERR_CLIENT_MISMATCH))];
                }
                let Some((host, true, _)) = parse_connection_data(data) else {
                    return vec![(from, error(&client, ERR_NOT_FOUND))];
                };
                if host == client {
                    return vec![(from, error(&client, ERR_SELF_CONNECT))];
                }
                let Some(&max) = self.hosts.get(&host) else {
                    return vec![(from, error(&client, ERR_NOT_FOUND))];
                };
                if self.links.get(&client) != Some(&host) && self.clients_of(&host) >= max as usize
                {
                    log!("ugs relay: host {} is full ({max})", hex(&host));
                    return vec![(from, pair(REJECTED, &host, &client))];
                }
                if self.links.insert(client, host).is_none() {
                    log!(
                        "ugs relay: {} connected to host {}",
                        hex(&client),
                        hex(&host)
                    );
                }
                vec![(from, pair(ACCEPTED, &host, &client))]
            }
            RELAY => {
                let (Some(src), Some(dst)) = (id_at(pkt, 4), id_at(pkt, 20)) else {
                    return vec![];
                };
                let Some(len) = pkt
                    .get(36..38)
                    .and_then(|b| <[u8; 2]>::try_from(b).ok())
                    .map(|b| u16::from_be_bytes(b) as usize)
                else {
                    return vec![];
                };
                if pkt.len() != 38 + len {
                    return vec![];
                }
                if !self.known(&src, from, now) {
                    return vec![(from, error(&src, ERR_CLIENT_MISMATCH))];
                }
                match self.bound.get(&dst) {
                    Some((to, _, _)) if self.linked(&src, &dst) => vec![(*to, pkt.to_vec())],
                    _ => vec![(from, error(&src, ERR_NOT_CONNECTED))],
                }
            }
            DISCONNECT => {
                let (Some(src), Some(dst)) = (id_at(pkt, 4), id_at(pkt, 20)) else {
                    return vec![];
                };
                if !self.known(&src, from, now) || !self.linked(&src, &dst) {
                    return vec![];
                }
                if self.links.get(&src) == Some(&dst) {
                    self.links.remove(&src);
                }
                if self.links.get(&dst) == Some(&src) {
                    self.links.remove(&dst);
                }
                match self.bound.get(&dst) {
                    Some((to, _, _)) => vec![(*to, pkt.to_vec())],
                    None => vec![],
                }
            }
            _ => vec![],
        }
    }
}

/// A GUID's text for 16 bytes, in RFC 4122 byte order.
pub fn guid(id: &AllocId) -> String {
    crate::util::encoding::guid(id)
}

/// Bind the relay UDP socket without `own::udp` so remote peers can reach it via the forwarder.
pub(super) fn bind_socket() -> std::io::Result<UdpSocket> {
    UdpSocket::bind((peerparty_core::bind_ip(), 0))
}

mod api;

pub(crate) use api::RelayState;
pub use api::{handle, serve, tick};

#[cfg(test)]
mod tests;
