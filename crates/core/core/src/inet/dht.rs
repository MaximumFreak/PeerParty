//! A small client for BitTorrent's public "mainline" DHT (BEP 5): millions of nodes that
//! store, for any 20-byte info-hash, the addresses that announced themselves under it.
//! Copies in the same room announce and look each other up under a topic only the room
//! code gives (see `code::RoomCode::topic`), so nobody needs a server of ours.
//!
//! We're a read-only node (BEP 43): we ask, announce and answer nothing, so nodes don't
//! put us in their routing tables or send us queries. A response's `ip` (BEP 42) tells
//! us our public address as a bonus. `implied_port` makes the nodes record the address
//! our packets come from, which is the NAT mapping the other side punches to.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

mod bencode;
#[cfg(any(test, feature = "test-util"))]
mod test_node;
#[cfg(test)]
mod tests;

use bencode::bytes;
pub use bencode::{B, compact, dict, is_dht, to_compact};
#[cfg(any(test, feature = "test-util"))]
pub use test_node::TestNode;

/// Default public BitTorrent DHT bootstrap nodes.
pub const BOOTSTRAP: &[&str] = &[
    "router.bittorrent.com:6881",
    "dht.transmissionbt.com:6881",
    "dht.libtorrent.org:25401",
    "router.utorrent.com:6881",
];

const ALPHA: usize = 6;
const K: usize = 8;
const MAX_CANDS: usize = 128;
/// Cached nodes added to one lookup (closest to the target): leaves room for the
/// bootstrap seeds and reaches them within a few timeouts if the cache went stale.
const MAX_CACHED_LOOKUP: usize = K * 2;
const QUERY_TIMEOUT: Duration = Duration::from_secs(2);
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(25);
const MAX_NODES: usize = 256;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Ask {
    New,
    Asked(Instant),
    Replied,
    Failed,
}

struct Cand {
    addr: SocketAddr,
    dist: [u8; 20],
    ask: Ask,
    token: Option<Vec<u8>>,
}

struct Lookup {
    id: u64,
    target: [u8; 20],
    announce: Option<u16>,
    started: Instant,
    cands: Vec<Cand>,
    values: usize,
    evicted: usize,
    seeded: bool,
}

impl Lookup {
    fn add(&mut self, addr: SocketAddr, node: Option<[u8; 20]>) {
        if self.cands.iter().any(|c| c.addr == addr) {
            return;
        }
        let dist = match node {
            Some(n) => {
                let mut d = [0u8; 20];
                for ((out, a), b) in d.iter_mut().zip(n).zip(self.target) {
                    *out = a ^ b;
                }
                d
            }
            None => [0xFF; 20],
        };
        let at = self.cands.partition_point(|c| c.dist <= dist);
        if at >= MAX_CANDS {
            return;
        }
        self.cands.insert(
            at,
            Cand {
                addr,
                dist,
                ask: Ask::New,
                token: None,
            },
        );
        self.cands.truncate(MAX_CANDS);
    }
}

struct Pending {
    to: SocketAddr,
    sent: Instant,
    lookup: u64,
    announce: bool,
}

/// How a lookup went, for the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Done {
    /// Lookup identifier returned by `Dht::lookup`.
    pub id: u64,
    /// 20-byte info-hash queried by the lookup.
    pub target: [u8; 20],
    /// Number of DHT nodes that replied.
    pub replied: usize,
    /// Number of peer addresses returned in `values`.
    pub values: usize,
    /// Number of nodes we sent `announce_peer` to.
    pub announced: usize,
    /// Dead cached nodes dropped during this lookup.
    pub evicted: usize,
    /// Whether this lookup queried any bootstrap seed.
    pub seeded: bool,
    /// Whether this lookup hit LOOKUP_TIMEOUT before settling.
    pub timed_out: bool,
}

/// An `announce_peer` due: to, topic, port, token, lookup id.
type Announce = (SocketAddr, [u8; 20], u16, Vec<u8>, u64);

/// Read-only BitTorrent mainline DHT client (BEP 5, BEP 42, BEP 43).
pub struct Dht {
    id: [u8; 20],
    seeds: Vec<SocketAddr>,
    nodes: VecDeque<([u8; 20], SocketAddr)>,
    next_txn: u16,
    next_lookup: u64,
    pending: HashMap<[u8; 2], Pending>,
    next_pending_expire: Option<Instant>,
    lookups: Vec<Lookup>,
    out: Vec<(SocketAddr, Vec<u8>)>,
    found: Vec<([u8; 20], SocketAddr)>,
    /// Our address as the nodes see it (BEP 42's `ip`): two of them must agree on the IP;
    /// the port is the latest agreeing node's (see `told_address`).
    pub external: Option<SocketAddr>,
    /// What nodes lately said it is, and which node said it (one say each).
    said: Vec<(IpAddr, SocketAddr)>,
    /// Responses so far, from any node.
    pub replies: u64,
    /// Accept nodes on private or loopback addresses (the tests' local network).
    pub allow_private: bool,
    /// The port the router forwards to us (`portmap`): announced as it is, instead of
    /// the nodes taking the one our packets come from.
    pub mapped_port: Option<u16>,
}

/// Whether an address a node handed us (another node's, or a player's) is one on the
/// internet: anything else is somewhere on this network, or nowhere, and is not sent to.
fn public(addr: &SocketAddr) -> bool {
    match addr.ip() {
        IpAddr::V4(ip) => {
            let o = ip.octets();
            addr.port() != 0
                && !(ip.is_private() || ip.is_loopback() || ip.is_link_local() || ip.is_broadcast()
                    || ip.is_multicast() || ip.is_unspecified() || o[0] == 0
                    // Carrier NAT, the stand-in range, and addresses never given out.
                    || (o[0] == 100 && o[1] & 0xC0 == 64) || (o[0] == 198 && o[1] & 0xFE == 18) || o[0] >= 240)
        }
        IpAddr::V6(_) => false,
    }
}

impl Dht {
    /// Creates a new DHT client seeded with `seeds` and `cached` nodes.
    pub fn new(seeds: Vec<SocketAddr>, cached: Vec<([u8; 20], SocketAddr)>) -> Dht {
        Dht {
            id: super::crypto::random_array(),
            seeds,
            nodes: VecDeque::from(cached),
            next_txn: u16::from_le_bytes(super::crypto::random_array()),
            next_lookup: 1,
            pending: HashMap::new(),
            next_pending_expire: None,
            lookups: Vec::new(),
            out: Vec::new(),
            found: Vec::new(),
            external: None,
            said: Vec::new(),
            replies: 0,
            allow_private: false,
            mapped_port: None,
        }
    }

    /// Replaces the bootstrap seed addresses used for new lookups.
    pub fn set_seeds(&mut self, seeds: Vec<SocketAddr>) {
        self.seeds = seeds;
    }

    /// Nodes that answered us, closest-first to nothing in particular: for the cache.
    pub fn good_nodes(&self) -> Vec<([u8; 20], SocketAddr)> {
        self.nodes.iter().copied().collect()
    }

    /// Number of nodes that answered us, without cloning the table.
    pub fn good_node_count(&self) -> usize {
        self.nodes.len()
    }

    /// Returns `true` if at least one lookup is currently in progress.
    pub fn busy(&self) -> bool {
        !self.lookups.is_empty()
    }

    /// Looks up who announced `target`, then announces us under it when `announce` (our
    /// port; the nodes use the one our packets come from).
    pub fn lookup(&mut self, target: [u8; 20], announce: Option<u16>, now: Instant) -> u64 {
        let id = self.next_lookup;
        self.next_lookup += 1;
        let mut l = Lookup {
            id,
            target,
            announce,
            started: now,
            cands: Vec::new(),
            values: 0,
            evicted: 0,
            seeded: false,
        };
        // Seed with the closest cached nodes only, leaving room for the bootstrap seeds:
        // a stale cache full of dead nodes must never crowd them out or burn the whole
        // lookup timeout before falling back to them.
        let cached_cap = MAX_CACHED_LOOKUP.min(MAX_CANDS.saturating_sub(self.seeds.len()));
        if cached_cap > 0 && !self.nodes.is_empty() {
            let mut closest: Vec<([u8; 20], SocketAddr, [u8; 20])> = self
                .nodes
                .iter()
                .map(|&(n, a)| {
                    let mut dist = [0u8; 20];
                    for ((out, x), y) in dist.iter_mut().zip(n).zip(target) {
                        *out = x ^ y;
                    }
                    (dist, a, n)
                })
                .collect();
            if closest.len() > cached_cap {
                closest.select_nth_unstable_by_key(cached_cap, |(dist, _, n)| (*dist, *n));
                closest.truncate(cached_cap);
            }
            closest.sort_unstable_by_key(|(dist, _, n)| (*dist, *n));
            for (_, a, n) in closest {
                l.add(a, Some(n));
            }
        }
        for s in &self.seeds {
            l.add(*s, None);
        }
        self.lookups.push(l);
        id
    }

    fn txn(&mut self) -> [u8; 2] {
        self.next_txn = self.next_txn.wrapping_add(1);
        self.next_txn.to_be_bytes()
    }

    fn note_pending_expire(&mut self, at: Instant) {
        self.next_pending_expire = Some(match self.next_pending_expire {
            Some(cur) => cur.min(at),
            None => at,
        });
    }

    fn query(&mut self, to: SocketAddr, q: &str, args: Vec<(&str, B)>, lookup: u64, now: Instant) {
        let t = self.txn();
        let mut a = vec![("id", bytes(&self.id))];
        a.extend(args);
        let msg = dict(vec![
            ("a", dict(a)),
            ("q", bytes(q.as_bytes())),
            ("ro", B::Int(1)),
            ("t", bytes(&t)),
            ("y", bytes(b"q")),
        ]);
        self.pending.insert(
            t,
            Pending {
                to,
                sent: now,
                lookup,
                announce: q == "announce_peer",
            },
        );
        self.note_pending_expire(now + QUERY_TIMEOUT * 2);
        self.out.push((to, msg.to_vec()));
    }

    /// Sends what's due and finishes lookups; returns the ones that finished.
    pub fn tick(&mut self, now: Instant) -> Vec<Done> {
        if self.next_pending_expire.is_some_and(|t| now >= t) {
            let ttl = QUERY_TIMEOUT * 2;
            let mut next: Option<Instant> = None;
            self.pending.retain(|_, p| {
                let keep = now.duration_since(p.sent) < ttl;
                if keep {
                    let exp = p.sent + ttl;
                    next = Some(match next {
                        Some(cur) => cur.min(exp),
                        None => exp,
                    });
                }
                keep
            });
            self.next_pending_expire = next;
        }
        let mut done = Vec::new();
        let mut sends: Vec<(SocketAddr, [u8; 20], u64)> = Vec::new();
        let mut announces: Vec<Announce> = Vec::new();
        let seeds = &self.seeds;
        let nodes = &mut self.nodes;
        self.lookups.retain_mut(|l| {
            for c in &mut l.cands {
                if let Ask::Asked(at) = c.ask
                    && now.duration_since(at) >= QUERY_TIMEOUT
                {
                    c.ask = Ask::Failed;
                    let before = nodes.len();
                    nodes.retain(|(_, a)| *a != c.addr);
                    if nodes.len() < before {
                        l.evicted += before - nodes.len();
                    }
                }
            }
            let mut live = [0usize; K * 2];
            let mut live_len = 0usize;
            for (i, c) in l.cands.iter().enumerate() {
                if c.ask != Ask::Failed {
                    if let Some(slot) = live.get_mut(live_len) {
                        *slot = i;
                        live_len += 1;
                    } else {
                        break;
                    }
                }
            }
            let window = live.get(..live_len).unwrap_or(&[]);
            let mut outstanding = window
                .iter()
                .filter(|&&i| {
                    l.cands
                        .get(i)
                        .is_some_and(|c| matches!(c.ask, Ask::Asked(_)))
                })
                .count();
            for &i in window {
                if outstanding >= ALPHA {
                    break;
                }
                if let Some(cand) = l.cands.get_mut(i)
                    && cand.ask == Ask::New
                {
                    cand.ask = Ask::Asked(now);
                    if seeds.contains(&cand.addr) {
                        l.seeded = true;
                    }
                    sends.push((cand.addr, l.target, l.id));
                    outstanding += 1;
                }
            }
            let closest = live.get(..live_len.min(K)).unwrap_or(window);
            let settled = outstanding == 0
                && closest
                    .iter()
                    .all(|&i| l.cands.get(i).is_some_and(|c| c.ask == Ask::Replied));
            let timed_out = now.duration_since(l.started) >= LOOKUP_TIMEOUT;
            if !(settled || timed_out || live_len == 0) {
                return true;
            }
            let mut replied = 0usize;
            let mut announced = 0usize;
            for c in &l.cands {
                if c.ask == Ask::Replied {
                    replied += 1;
                    if let Some(port) = l.announce
                        && announced < K
                        && let Some(tok) = c.token.as_ref()
                    {
                        announces.push((c.addr, l.target, port, tok.clone(), l.id));
                        announced += 1;
                    }
                }
            }
            done.push(Done {
                id: l.id,
                target: l.target,
                replied,
                values: l.values,
                announced,
                evicted: l.evicted,
                seeded: l.seeded,
                timed_out: timed_out && !settled && live_len != 0,
            });
            false
        });
        for (to, target, lookup) in sends {
            self.query(
                to,
                "get_peers",
                vec![("info_hash", bytes(&target))],
                lookup,
                now,
            );
        }
        for (to, target, port, token, lookup) in announces {
            let (implied, port) = match self.mapped_port {
                Some(p) => (0, p),
                None => (1, port),
            };
            self.query(
                to,
                "announce_peer",
                vec![
                    ("implied_port", B::Int(implied)),
                    ("info_hash", bytes(&target)),
                    ("port", B::Int(port as i64)),
                    ("token", B::Bytes(token)),
                ],
                lookup,
                now,
            );
        }
        done
    }

    /// Handles a datagram from the DHT. `false` when it isn't a response of ours.
    pub fn handle(&mut self, from: SocketAddr, d: &[u8]) -> bool {
        let Some(msg) = B::decode(d) else {
            return false;
        };
        let Some(t) = msg
            .get("t")
            .and_then(B::bytes)
            .and_then(|t| <[u8; 2]>::try_from(t).ok())
        else {
            return false;
        };
        let p = match self.pending.entry(t) {
            std::collections::hash_map::Entry::Occupied(e) if e.get().to == from => e.remove(),
            _ => return false,
        };
        let y = msg.get("y").and_then(B::bytes);
        if y == Some(b"r")
            && let Some(ip) = msg.get("ip").and_then(B::bytes).and_then(compact)
        {
            self.told_address(from.ip(), ip);
        }
        let Some(lookup) = self.lookups.iter_mut().find(|l| l.id == p.lookup) else {
            return true;
        };
        let cand = lookup.cands.iter_mut().find(|c| c.addr == from);
        if y != Some(b"r") {
            if let Some(c) = cand {
                c.ask = Ask::Failed;
            }
            let before = self.nodes.len();
            self.nodes.retain(|(_, a)| *a != from);
            if self.nodes.len() < before {
                lookup.evicted += before - self.nodes.len();
            }
            return true;
        }
        self.replies += 1;
        if p.announce {
            return true;
        }
        let Some(r) = msg.get("r") else { return true };
        let node = r
            .get("id")
            .and_then(B::bytes)
            .and_then(|i| <[u8; 20]>::try_from(i).ok());
        let mut dist_changed = false;
        if let Some(c) = cand {
            c.ask = Ask::Replied;
            c.token = r.get("token").and_then(B::bytes).map(<[u8]>::to_vec);
            if let Some(n) = node {
                let mut dist = [0u8; 20];
                for ((out, x), y) in dist.iter_mut().zip(n).zip(lookup.target) {
                    *out = x ^ y;
                }
                if c.dist != dist {
                    c.dist = dist;
                    dist_changed = true;
                }
            }
        }
        if dist_changed {
            lookup.cands.sort_by_key(|a| a.dist);
        }
        if let Some(n) = node {
            self.nodes.retain(|(_, a)| *a != from);
            if self.nodes.len() >= MAX_NODES {
                self.nodes.pop_front();
            }
            self.nodes.push_back((n, from));
        }
        if let Some(nodes) = r.get("nodes").and_then(B::bytes) {
            for c in nodes.as_chunks::<26>().0 {
                let (Ok(id), Some(addr)) = (<[u8; 20]>::try_from(&c[..20]), compact(&c[20..]))
                else {
                    continue;
                };
                if self.allow_private || public(&addr) {
                    lookup.add(addr, Some(id));
                }
            }
        }
        if let Some(B::List(values)) = r.get("values") {
            for v in values {
                // Players are on the internet, like nodes: a node naming this PC, the
                // router or anything else on this network as one would have us send
                // our handshakes there.
                if let Some(addr) = v
                    .bytes()
                    .and_then(compact)
                    .filter(|a| self.allow_private || public(a))
                {
                    lookup.values += 1;
                    self.found.push((lookup.target, addr));
                }
            }
        }
        true
    }

    /// A node says our address is `said`. One node's word isn't taken: what we believe
    /// our address to be is never punched to, so a node that named a friend's address
    /// would keep us from that friend. Two nodes at different addresses must agree on
    /// the IP. Only the IP: behind a symmetric NAT each node sees us from a different
    /// port, so the full addresses would never agree, and the IP check alone still stops
    /// a single lying node. The port kept is the one the latest agreeing node saw.
    fn told_address(&mut self, by: IpAddr, said: SocketAddr) {
        if !(self.allow_private || public(&said)) {
            return;
        }
        self.said.retain(|(b, _)| *b != by);
        self.said.push((by, said));
        if self.said.len() > 16 {
            self.said.remove(0);
        }
        if self.allow_private
            || self
                .said
                .iter()
                .filter(|(_, s)| s.ip() == said.ip())
                .count()
                >= 2
        {
            self.external = Some(said);
        }
    }

    /// Drains queued outbound DHT datagrams to send on the UDP socket.
    pub fn drain_out(&mut self) -> Vec<(SocketAddr, Vec<u8>)> {
        std::mem::take(&mut self.out)
    }

    /// Addresses announced under a topic we looked up.
    pub fn drain_found(&mut self) -> Vec<([u8; 20], SocketAddr)> {
        std::mem::take(&mut self.found)
    }
}
