//! GameSpy NAT Negotiation (`natneg`) UDP 27901 stand-in.
//!
//! Handles `INIT` / `INITACK`, `PREINIT` / `PREINIT_ACK`, `CONNECT` pairing between
//! two peers sharing a negotiation cookie, `CONNECT_ACK`, `ADDRESS_CHECK` /
//! `ADDRESS_REPLY`, `NATIFY_REQUEST`, `REPORT` / `REPORT_ACK`, and `ERTTEST` / `ERTACK`.

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::{Duration, Instant};

use peerparty_core::sync::traced::Mutex;

/// Standard GameSpy NAT Negotiation UDP port.
pub(crate) const NATNEG_PORT_DEFAULT: u16 = 27901;

/// 6-byte GameSpy NatNeg packet magic prefix.
pub(crate) const NN_MAGIC: [u8; 6] = [0xFD, 0xFC, 0x1E, 0x66, 0x6A, 0xB2];

pub(crate) const NN_INIT: u8 = 0;
pub(crate) const NN_INITACK: u8 = 1;
pub(crate) const NN_ERTTEST: u8 = 2;
pub(crate) const NN_ERTACK: u8 = 3;
pub(crate) const NN_CONNECT: u8 = 5;
pub(crate) const NN_CONNECT_ACK: u8 = 6;
pub(crate) const NN_ADDRESS_CHECK: u8 = 10;
pub(crate) const NN_ADDRESS_REPLY: u8 = 11;
pub(crate) const NN_NATIFY_REQUEST: u8 = 12;
pub(crate) const NN_REPORT: u8 = 13;
pub(crate) const NN_REPORT_ACK: u8 = 14;
pub(crate) const NN_PREINIT: u8 = 15;
pub(crate) const NN_PREINIT_ACK: u8 = 16;

const MAX_PENDING_COOKIES: usize = 256;
const COOKIE_TTL: Duration = Duration::from_secs(30);

static NATNEG_PORT: AtomicU16 = AtomicU16::new(NATNEG_PORT_DEFAULT);

#[derive(Clone, Copy, Debug)]
struct PendingPeer {
    /// Socket address from which the peer sent `INIT` (reply destination).
    reply_addr: SocketAddrV4,
    /// Reachable IPv4:port advertised to the counterpart in `CONNECT`.
    connect_ip: Ipv4Addr,
    connect_port: u16,
    version: u8,
}

#[derive(Clone, Debug)]
struct CookieEntry {
    peers: [Option<PendingPeer>; 2],
    updated: Instant,
}

struct CookieStore {
    map: HashMap<u32, CookieEntry>,
    next_expire: Option<Instant>,
}

impl CookieStore {
    fn new() -> Self {
        Self {
            map: HashMap::new(),
            next_expire: None,
        }
    }

    fn note_expire(&mut self, expire_at: Instant) {
        self.next_expire = Some(self.next_expire.map_or(expire_at, |t| t.min(expire_at)));
    }

    fn prune_expired(&mut self, now: Instant) {
        if self.next_expire.is_none_or(|t| now < t) {
            return;
        }
        let mut next: Option<Instant> = None;
        self.map.retain(|_, e| {
            let keep = now.duration_since(e.updated) < COOKIE_TTL;
            if keep {
                let expire_at = e.updated + COOKIE_TTL;
                next = Some(next.map_or(expire_at, |t| t.min(expire_at)));
            }
            keep
        });
        self.next_expire = next;
    }

    fn remove(&mut self, cookie: u32) {
        self.map.remove(&cookie);
        if self.map.is_empty() {
            self.next_expire = None;
        }
    }

    fn insert_peer(
        &mut self,
        cookie: u32,
        slot: usize,
        peer: PendingPeer,
        now: Instant,
    ) -> Option<(PendingPeer, PendingPeer)> {
        self.prune_expired(now);
        if self.map.len() >= MAX_PENDING_COOKIES
            && !self.map.contains_key(&cookie)
            && let Some(evict_key) = self
                .map
                .iter()
                .min_by_key(|(_, e)| {
                    let complete = e.peers[0].is_some() && e.peers[1].is_some();
                    (!complete, e.updated)
                })
                .map(|(k, _)| *k)
        {
            self.map.remove(&evict_key);
        }
        let entry = self.map.entry(cookie).or_insert_with(|| CookieEntry {
            peers: [None, None],
            updated: now,
        });
        if let Some(p) = entry.peers.get_mut(slot) {
            *p = Some(peer);
        }
        entry.updated = now;
        let pair = if let (Some(p0), Some(p1)) = (entry.peers[0], entry.peers[1]) {
            Some((p0, p1))
        } else {
            None
        };
        self.note_expire(now + COOKIE_TTL);
        pair
    }
}

/// Stateful GameSpy NatNeg UDP packet processor.
pub struct NatNegServer {
    cookies: Mutex<CookieStore>,
}

impl NatNegServer {
    /// Creates a new empty NAT negotiation server state.
    pub fn new() -> Self {
        Self {
            cookies: Mutex::new("gamespy.natneg.cookies", CookieStore::new()),
        }
    }

    /// Processes one incoming NatNeg UDP datagram and returns zero or more `(dest, packet)` replies.
    pub fn handle_datagram(&self, data: &[u8], from: SocketAddr) -> Vec<(SocketAddr, Vec<u8>)> {
        let SocketAddr::V4(from_v4) = from else {
            return Vec::new();
        };
        let Some((hdr, _)) = data.split_first_chunk::<12>() else {
            return Vec::new();
        };
        if hdr[..6] != NN_MAGIC {
            return Vec::new();
        }

        let version = hdr[6];
        let record_type = hdr[7];
        let cookie = u32::from_be_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]);

        match record_type {
            NN_INIT => self.handle_init(data, from_v4, version, cookie),
            NN_PREINIT => {
                let client_index = data.get(12).copied().unwrap_or(0);
                let mut reply = Vec::with_capacity(14);
                reply.extend_from_slice(&NN_MAGIC);
                reply.push(version);
                reply.push(NN_PREINIT_ACK);
                reply.extend_from_slice(&cookie.to_be_bytes());
                reply.push(client_index);
                reply.push(0); // state = ready
                vec![(SocketAddr::V4(from_v4), reply)]
            }
            NN_ADDRESS_CHECK | NN_NATIFY_REQUEST => {
                let port_type = data.get(12).copied().unwrap_or(0);
                let client_index = data.get(13).copied().unwrap_or(0);
                vec![(
                    SocketAddr::V4(from_v4),
                    build_address_reply(version, cookie, port_type, client_index, from_v4),
                )]
            }
            NN_ERTTEST => {
                let mut reply = data.to_vec();
                if let Some(b) = reply.get_mut(7) {
                    *b = NN_ERTACK;
                }
                vec![(SocketAddr::V4(from_v4), reply)]
            }
            NN_REPORT => {
                let port_type = data.get(12).copied().unwrap_or(0);
                let client_index = data.get(13).copied().unwrap_or(0);
                let mut reply = Vec::with_capacity(14);
                reply.extend_from_slice(&NN_MAGIC);
                reply.push(version);
                reply.push(NN_REPORT_ACK);
                reply.extend_from_slice(&cookie.to_be_bytes());
                reply.push(port_type);
                reply.push(client_index);
                vec![(SocketAddr::V4(from_v4), reply)]
            }
            NN_CONNECT_ACK => {
                let mut store = self.cookies.lock();
                store.remove(cookie);
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn handle_init(
        &self,
        data: &[u8],
        from_v4: SocketAddrV4,
        version: u8,
        cookie: u32,
    ) -> Vec<(SocketAddr, Vec<u8>)> {
        // INIT: [magic(6), ver(1), 0, cookie(4), port_type(1), client_index(1), use_gameport(1), local_ip(4), local_port(2)]
        let port_type = data.get(12).copied().unwrap_or(0);
        let client_index = data.get(13).copied().unwrap_or(0);
        let local_ip = data
            .get(15..19)
            .and_then(|s| <[u8; 4]>::try_from(s).ok())
            .map_or(*from_v4.ip(), Ipv4Addr::from);
        let local_port = data
            .get(19..21)
            .and_then(|s| <[u8; 2]>::try_from(s).ok())
            .map_or_else(|| from_v4.port(), u16::from_be_bytes);

        let connect_ip = if local_ip.is_unspecified() {
            *from_v4.ip()
        } else {
            local_ip
        };
        let connect_port = if local_port == 0 {
            from_v4.port()
        } else {
            local_port
        };

        let mut replies = Vec::with_capacity(3);
        let mut init_ack = Vec::with_capacity(14);
        init_ack.extend_from_slice(&NN_MAGIC);
        init_ack.push(version);
        init_ack.push(NN_INITACK);
        init_ack.extend_from_slice(&cookie.to_be_bytes());
        init_ack.push(port_type);
        init_ack.push(client_index);
        replies.push((SocketAddr::V4(from_v4), init_ack));

        let slot = usize::from(client_index & 1);
        let now = Instant::now();
        let peer = PendingPeer {
            reply_addr: from_v4,
            connect_ip,
            connect_port,
            version,
        };

        let pair = self.cookies.lock().insert_peer(cookie, slot, peer, now);

        if let Some((p0, p1)) = pair {
            replies.push((
                SocketAddr::V4(p0.reply_addr),
                build_connect(p0.version, cookie, p1.connect_ip, p1.connect_port),
            ));
            replies.push((
                SocketAddr::V4(p1.reply_addr),
                build_connect(p1.version, cookie, p0.connect_ip, p0.connect_port),
            ));
        }

        replies
    }
}

impl Default for NatNegServer {
    fn default() -> Self {
        Self::new()
    }
}

fn build_connect(version: u8, cookie: u32, remote_ip: Ipv4Addr, remote_port: u16) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(20);
    pkt.extend_from_slice(&NN_MAGIC);
    pkt.push(version);
    pkt.push(NN_CONNECT);
    pkt.extend_from_slice(&cookie.to_be_bytes());
    pkt.extend_from_slice(&remote_ip.octets());
    pkt.extend_from_slice(&remote_port.to_be_bytes());
    pkt.push(1); // got_data = 1
    pkt.push(0); // finished = FINISHED_NOERROR (0)
    pkt
}

fn build_address_reply(
    version: u8,
    cookie: u32,
    port_type: u8,
    client_index: u8,
    addr: SocketAddrV4,
) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(21);
    pkt.extend_from_slice(&NN_MAGIC);
    pkt.push(version);
    pkt.push(NN_ADDRESS_REPLY);
    pkt.extend_from_slice(&cookie.to_be_bytes());
    pkt.push(port_type);
    pkt.push(client_index);
    pkt.push(0); // use_gameport
    pkt.extend_from_slice(&addr.ip().octets());
    pkt.extend_from_slice(&addr.port().to_be_bytes());
    pkt
}

/// Starts the local GameSpy NatNeg UDP server on `ip:27901` (once per process).
pub(crate) fn ensure_udp_server(ip: Ipv4Addr) -> Option<u16> {
    static STARTED: OnceLock<Option<u16>> = OnceLock::new();
    *STARTED.get_or_init(|| {
        let sock = UdpSocket::bind(SocketAddrV4::new(ip, NATNEG_PORT_DEFAULT))
            .or_else(|_| UdpSocket::bind(SocketAddrV4::new(ip, 0)))
            .ok()?;
        let port = sock.local_addr().ok()?.port();
        let _ = sock.set_read_timeout(Some(Duration::from_millis(250)));
        let server = NatNegServer::new();
        let spawned = std::thread::Builder::new()
            .name("peerparty-gamespy-natneg".into())
            .spawn(move || {
                let mut buf = [0u8; 2048];
                loop {
                    match sock.recv_from(&mut buf) {
                        Ok((n, peer)) => {
                            if let Some(pkt) = buf.get(..n) {
                                for (dest, reply) in server.handle_datagram(pkt, peer) {
                                    let _ = sock.send_to(&reply, dest);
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
                NATNEG_PORT.store(port, Ordering::Relaxed);
                peerparty_core::own::udp(port).forever();
                crate::log!("gamespy natneg udp on {ip}:{port}");
                Some(port)
            }
            Err(e) => {
                crate::log!("gamespy natneg spawn failed: {e}");
                None
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn init_pkt(cookie: u32, client_index: u8) -> Vec<u8> {
        let mut p = Vec::with_capacity(21);
        p.extend_from_slice(&NN_MAGIC);
        p.push(3); // version
        p.push(NN_INIT);
        p.extend_from_slice(&cookie.to_be_bytes());
        p.push(0); // port_type
        p.push(client_index);
        p.push(0); // use_gameport
        p.extend_from_slice(&[127, 0, 0, 1]);
        p.extend_from_slice(&27901u16.to_be_bytes());
        debug_assert_eq!(p.len(), 21);
        p
    }

    #[test]
    fn evicts_complete_cookie_before_older_partial_cookie() {
        let server = NatNegServer::new();
        let peer_a = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 40001));
        let peer_b = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 40002));
        // Cookie 1: partial (oldest).
        server.handle_datagram(&init_pkt(1, 0), peer_a);
        // Cookie 2: complete (newer than cookie 1).
        server.handle_datagram(&init_pkt(2, 0), peer_a);
        server.handle_datagram(&init_pkt(2, 1), peer_b);
        // Fill remaining slots with partial cookies.
        for c in 3..=(MAX_PENDING_COOKIES as u32) {
            server.handle_datagram(&init_pkt(c, 0), peer_a);
        }
        // Trigger eviction with one more cookie.
        server.handle_datagram(&init_pkt(MAX_PENDING_COOKIES as u32 + 1, 0), peer_a);
        let store = server.cookies.lock();
        assert_eq!(store.map.len(), MAX_PENDING_COOKIES);
        assert!(
            store.map.contains_key(&1),
            "older partial cookie must survive"
        );
        assert!(
            !store.map.contains_key(&2),
            "complete cookie must be evicted first"
        );
    }

    fn test_peer(port: u16) -> PendingPeer {
        PendingPeer {
            reply_addr: SocketAddrV4::new(Ipv4Addr::LOCALHOST, port),
            connect_ip: Ipv4Addr::LOCALHOST,
            connect_port: port,
            version: 3,
        }
    }

    #[test]
    fn cookie_store_empty_fast_path_skips_sweep() {
        let mut store = CookieStore::new();
        let base = Instant::now();
        assert_eq!(store.next_expire, None);
        store.prune_expired(base);
        assert_eq!(store.next_expire, None);
        assert!(store.map.is_empty());
    }

    #[test]
    fn cookie_store_unexpired_fast_path_and_exact_boundary() {
        let mut store = CookieStore::new();
        let base = Instant::now();
        store.insert_peer(1, 0, test_peer(40001), base);
        assert_eq!(store.next_expire, Some(base + COOKIE_TTL));

        // 1 ns before TTL: fast path keeps the entry and cached expiry.
        store.prune_expired(base + COOKIE_TTL - Duration::from_nanos(1));
        assert!(store.map.contains_key(&1));
        assert_eq!(store.next_expire, Some(base + COOKIE_TTL));

        // Exact boundary (now == updated + COOKIE_TTL): must sweep and evict.
        store.prune_expired(base + COOKIE_TTL);
        assert!(!store.map.contains_key(&1));
        assert_eq!(store.next_expire, None);
    }

    #[test]
    fn cookie_store_partial_expiry_advances_next_expire() {
        let mut store = CookieStore::new();
        let base = Instant::now();
        let t2 = base + Duration::from_secs(10);
        store.insert_peer(1, 0, test_peer(40001), base);
        store.insert_peer(2, 0, test_peer(40002), t2);
        assert_eq!(store.next_expire, Some(base + COOKIE_TTL));

        // Sweep at cookie 1's expiry evicts cookie 1 and advances next_expire to cookie 2.
        store.prune_expired(base + COOKIE_TTL);
        assert!(!store.map.contains_key(&1));
        assert!(store.map.contains_key(&2));
        assert_eq!(store.next_expire, Some(t2 + COOKIE_TTL));

        // Before cookie 2's expiry: cookie 2 stays.
        store.prune_expired(t2 + COOKIE_TTL - Duration::from_nanos(1));
        assert!(store.map.contains_key(&2));
        assert_eq!(store.next_expire, Some(t2 + COOKIE_TTL));

        // At cookie 2's exact expiry: map empties and next_expire resets to None.
        store.prune_expired(t2 + COOKIE_TTL);
        assert!(store.map.is_empty());
        assert_eq!(store.next_expire, None);
    }

    #[test]
    fn cookie_store_refresh_before_expiry_survives_and_advances() {
        let mut store = CookieStore::new();
        let base = Instant::now();
        let refresh = base + Duration::from_secs(10);
        store.insert_peer(1, 0, test_peer(40001), base);
        assert_eq!(store.next_expire, Some(base + COOKIE_TTL));

        // Refreshing cookie 1 keeps next_expire as conservative lower bound.
        store.insert_peer(1, 1, test_peer(40002), refresh);
        assert_eq!(store.next_expire, Some(base + COOKIE_TTL));

        // At original expiry, sweep sees updated timestamp, keeps cookie 1, and advances next_expire.
        store.prune_expired(base + COOKIE_TTL);
        assert!(store.map.contains_key(&1));
        assert_eq!(store.next_expire, Some(refresh + COOKIE_TTL));

        // At refreshed expiry, cookie 1 is evicted.
        store.prune_expired(refresh + COOKIE_TTL);
        assert!(!store.map.contains_key(&1));
        assert_eq!(store.next_expire, None);
    }
}
