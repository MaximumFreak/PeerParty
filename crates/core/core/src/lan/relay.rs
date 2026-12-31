//! A connection that runs through another player: when only the link between two players
//! breaks (A and the lobby's owner O) while both still reach a third (B, in a lobby with
//! both), A's and O's meshes connect to each other again through B. B carries the bytes
//! of that connection as `Msg::Relay` on its own two connections and can't read them:
//! the two ends agree on keys first (an X25519 exchange, each half signed with the
//! end's identity key, the key its id is the hash of) and everything after is sealed
//! (ChaCha20-Poly1305, numbered each way), so B sees only how much passes. The
//! connection itself is an ordinary mesh connection, its hellos and proofs end to end
//! too, and the two pick up their session where it left (`link`) as after any dropped
//! connection: the game sees nothing. It ranks below every direct path (`lan::rank`), so
//! a direct one that comes back takes over as a better path does. Each end's mesh talks
//! to a loopback socket (as for an internet tunnel): the side that starts it has its
//! mesh dial a listener of ours, the other connects to its own mesh.
//!
//! Either side may start one: the lower id first, the higher a moment later
//! (RELAY_AFTER_HIGHER), and when both did, the lower id's goes ahead. A link can die
//! with only one side noticing for a while (the other's socket still looks open): an
//! offer names the connection its sender lost (both handshake numbers, signed), and
//! when that is the one we still have, ours is gone too, so its place is kept from
//! then (`Inner::lost`) instead of waiting until we notice. An offer kept and sent again
//! later names a connection we no longer have, and changes nothing.
//!
//! Without it, a member cut off from the owner alone was out of the lobby (the owner
//! dropped it once LINK_GRACE was up, `Msg::OwnerCheck` told it so); that still happens
//! when no member can carry the connection.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Weak};
use std::thread;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use super::{Held, Inner, Role, State, Trust, rank};
use crate::crypto::{Ephemeral, Keys};
use crate::hello::HelloRewriter;
use crate::id::PeerId;
use crate::identity_key as public;
use crate::inet;
use crate::wire::Msg;

mod handlers;
pub(super) use handlers::{drain, peer_gone, shutdown};

#[cfg(test)]
mod tests;

/// How long a peer's connection has been down before we try reaching it through another
/// player: a short break mends itself first.
const RELAY_AFTER: Duration = Duration::from_millis(500);
/// The higher id waits this long instead: the lower id's offer usually comes first.
const RELAY_AFTER_HIGHER: Duration = Duration::from_millis(1500);
/// How long one player in between gets to bring the connection up before the next is
/// tried.
const RELAY_TRY: Duration = Duration::from_secs(3);
/// Connections we carry for others, and that end here, at most.
const HOPS_MAX: usize = 32;
const ENDS_MAX: usize = 32;
/// Bytes read off our mesh's side of a relayed connection at a time.
const CHUNK: usize = 32 * 1024;
/// While the connection to the player in between has this much not yet written, we stop
/// reading our side for a moment: the connection runs at the pace of its slower half.
const BACKLOG: usize = 1 << 20;
/// A player in between whose connection to the far end has this much not yet written
/// ends the relayed connection rather than queue without end.
const HOP_QUEUE_MAX: usize = 8 << 20;
/// Per-message overhead charged against `HOP_QUEUE_MAX` for each queued `End::tx` chunk
/// (`Vec<u8>` buffer + channel node) so tiny `DATA` frames cannot amplify heap usage.
const END_QUEUE_OVERHEAD: usize = 64;
/// How long a pump waiting for the player in between to catch up (BACKLOG) sleeps
/// before it looks again, at most: nothing wakes it for that.
const WAIT_AT_MOST: Duration = Duration::from_millis(10);

/// One relayed connection that ends here: (the player in between, the far end, stream).
pub(super) type EndKey = (PeerId, PeerId, u64);

/// What a `Msg::Relay`'s data is between the two ends: the starter's offer, the far
/// end's answer, then sealed bytes of the mesh connection.
const OFFER: u8 = 1;
const ANSWER: u8 = 2;
const DATA: u8 = 3;
/// [OFFER][ephemeral key and nonce, 48][sender's handshake number, 16][receiver's, 16][signature, 64]
const OFFER_LEN: usize = 1 + 48 + 16 + 16 + 64;
/// [ANSWER][ephemeral key and nonce, 48][signature, 64]
const ANSWER_LEN: usize = 1 + 48 + 64;

/// A relayed connection that ends here.
struct End {
    /// What goes to our mesh's side of it.
    tx: Sender<Vec<u8>>,
    /// Plaintext bytes plus per-message overhead currently queued in `tx`, bounded at
    /// `HOP_QUEUE_MAX`.
    queued: Arc<AtomicUsize>,
    crypt: Crypt,
}

fn end_queue_charge(plain_len: usize) -> usize {
    plain_len.saturating_add(END_QUEUE_OVERHEAD)
}

fn enqueue_end(tx: &Sender<Vec<u8>>, queued: &AtomicUsize, data: Vec<u8>) -> bool {
    let charge = end_queue_charge(data.len());
    let prev = queued.fetch_add(charge, Ordering::Relaxed);
    if prev.saturating_add(charge) > HOP_QUEUE_MAX {
        queued.fetch_sub(charge, Ordering::Relaxed);
        return false;
    }
    if tx.send(data).is_err() {
        queued.fetch_sub(charge, Ordering::Relaxed);
        return false;
    }
    true
}

enum Crypt {
    /// We offered: the far end's answer keys it. Nothing goes out before.
    Offered(Ephemeral),
    /// Each way's next message number.
    Keyed { keys: Keys, sent: u64, got: u64 },
}

/// What both ends of one relayed connection feed the key exchange: the connection is
/// between these two, starter first, on this stream, and no other.
fn psk(starter: PeerId, far: PeerId, stream: u64) -> [u8; 32] {
    Sha256::new()
        .chain_update(b"peerparty relay v1 psk")
        .chain_update(starter.0)
        .chain_update(far.0)
        .chain_update(stream.to_le_bytes())
        .finalize()
        .into()
}

fn transcript(
    kind: &[u8],
    game: &str,
    from: PeerId,
    to: PeerId,
    stream: u64,
    parts: &[&[u8]],
) -> Vec<u8> {
    let mut t = kind.to_vec();
    t.extend_from_slice(&(game.len() as u32).to_le_bytes());
    t.extend_from_slice(game.as_bytes());
    t.extend_from_slice(&from.0);
    t.extend_from_slice(&to.0);
    t.extend_from_slice(&stream.to_le_bytes());
    for p in parts {
        t.extend_from_slice(p);
    }
    t
}

/// What an offer signs: the game, who to whom, the stream, its half of the exchange,
/// and the connection between the two it lost (its handshake numbers, sender's first).
fn offer_transcript(
    game: &str,
    from: PeerId,
    to: PeerId,
    stream: u64,
    blob: &[u8; 48],
    lost: (&[u8; 16], &[u8; 16]),
) -> Vec<u8> {
    transcript(b"offer", game, from, to, stream, &[blob, lost.0, lost.1])
}

/// What an answer signs: the same, with both halves of the exchange.
fn answer_transcript(
    game: &str,
    from: PeerId,
    to: PeerId,
    stream: u64,
    blob: &[u8; 48],
    offer: &[u8; 48],
) -> Vec<u8> {
    transcript(b"answer", game, from, to, stream, &[blob, offer])
}

/// An offer's parts: (blob, sender's number, receiver's number, signature).
type Offer = ([u8; 48], [u8; 16], [u8; 16], [u8; 64]);

fn parse_offer(d: &[u8]) -> Option<Offer> {
    if d.len() != OFFER_LEN || d.first() != Some(&OFFER) {
        return None;
    }
    Some((
        d.get(1..49)?.try_into().ok()?,
        d.get(49..65)?.try_into().ok()?,
        d.get(65..81)?.try_into().ok()?,
        d.get(81..)?.try_into().ok()?,
    ))
}

fn parse_answer(d: &[u8]) -> Option<([u8; 48], [u8; 64])> {
    if d.len() != ANSWER_LEN || d.first() != Some(&ANSWER) {
        return None;
    }
    Some((
        d.get(1..49)?.try_into().ok()?,
        d.get(49..)?.try_into().ok()?,
    ))
}

#[derive(Default)]
pub(super) struct Relays {
    /// Connections that end here.
    ends: HashMap<EndKey, End>,
    /// Connections we carry between two others: (lower id, higher id, stream).
    hops: HashSet<(PeerId, PeerId, u64)>,
    /// Peers we are trying to reach through another, by the far end.
    tries: HashMap<PeerId, Try>,
    /// Relay messages that came, handled outside `State::handle` (`drain`), in order.
    pub(super) inbox: Vec<(PeerId, Msg)>,
}

#[derive(Clone, Copy, Debug)]
enum TryPhase {
    /// Ready to pick the next untried hop.
    Idle,
    /// Active relay probe through `hop` on `stream`, started at `since`.
    Probing {
        hop: PeerId,
        stream: u64,
        since: Instant,
    },
    /// All candidate hops were tried (or listener failed); waiting before retrying.
    Cooldown { since: Instant },
}

impl TryPhase {
    fn active_probe(self) -> Option<(PeerId, u64)> {
        match self {
            TryPhase::Probing { hop, stream, .. } => Some((hop, stream)),
            TryPhase::Idle | TryPhase::Cooldown { .. } => None,
        }
    }
}

struct Try {
    phase: TryPhase,
    tried: Vec<PeerId>,
}

/// A relayed connection to start (`Lan::tick` dials it once the state is unlocked).
pub(super) struct Start {
    pub far: PeerId,
    pub key: EndKey,
    pub listener: TcpListener,
    pub rx: Receiver<Vec<u8>>,
    pub queued: Arc<AtomicUsize>,
}

fn hop_key(a: PeerId, b: PeerId, stream: u64) -> (PeerId, PeerId, u64) {
    (a.min(b), a.max(b), stream)
}

/// The worse of two ways of reaching us: what a relayed connection is trusted as.
fn worse(a: Trust, b: Trust) -> Trust {
    if rank(a, false) <= rank(b, false) {
        a
    } else {
        b
    }
}

/// Whether `a` and `b` are both in one lobby we're in (as we see it).
fn share_a_lobby(lobbies: &HashMap<String, Held>, a: PeerId, b: PeerId) -> bool {
    let in_it = |l: &crate::lobby::Lobby, p: PeerId| l.owner == p || l.member(p).is_some();
    lobbies
        .values()
        .any(|h| h.role != Role::Joining && in_it(&h.lobby, a) && in_it(&h.lobby, b))
}

/// Peers to try, every frame: a lobby peer whose connection has been down RELAY_AFTER
/// (RELAY_AFTER_HIGHER when our id is the higher) gets a relayed connection through a
/// player in a lobby with both of us, unless one is already coming up (its offer
/// reached us first); one that doesn't come up in RELAY_TRY, or is refused, gives way
/// to the next player.
pub(super) fn tick(inner: &Inner, s: &mut State, now: Instant) -> Vec<Start> {
    if !inner.relaying {
        return Vec::new();
    }
    let me = inner.me;
    // Back (by any path, this one too) or gone for good: nothing more to try.
    let done: Vec<PeerId> = s
        .relay
        .tries
        .keys()
        .filter(|far| {
            !s.peers
                .get(far)
                .is_some_and(|p| !p.phase.is_live() && !p.bye)
        })
        .copied()
        .collect();
    for far in done {
        s.relay.tries.remove(&far);
    }
    let down: Vec<PeerId> = s
        .peers
        .iter()
        .filter(|(id, p)| {
            let after = if me < **id {
                RELAY_AFTER
            } else {
                RELAY_AFTER_HIGHER
            };
            !p.bye
                && p.phase.is_grace()
                && p.phase
                    .grace_until()
                    .is_some_and(|until| now + inner.grace >= until + after)
        })
        .map(|(id, _)| *id)
        .filter(|far| {
            s.lobbies.values().any(|h| {
                h.role != Role::Joining && (h.lobby.owner == *far || h.lobby.member(*far).is_some())
            })
        })
        .collect();
    let mut starts = Vec::new();
    for far in down {
        let t = s.relay.tries.entry(far).or_insert(Try {
            phase: TryPhase::Idle,
            tried: Vec::new(),
        });
        match t.phase {
            // Still coming up, or refused (its end is gone) or too slow: the next one.
            TryPhase::Probing { hop, stream, since } => {
                let alive = s.relay.ends.contains_key(&(hop, far, stream));
                if alive && now.duration_since(since) < RELAY_TRY {
                    continue;
                }
                if alive {
                    s.relay.ends.remove(&(hop, far, stream));
                    s.send_to(
                        hop,
                        &Msg::RelayEnd {
                            stream,
                            from: me,
                            to: far,
                        },
                    );
                }
            }
            // Everyone tried: again after a while (the far end may not have seen its
            // connection drop yet, and refused).
            TryPhase::Cooldown { since } => {
                if now.duration_since(since) < RELAY_TRY {
                    continue;
                }
                t.tried.clear();
                t.phase = TryPhase::Idle;
            }
            TryPhase::Idle => {}
        }
        let Some(t) = s.relay.tries.get(&far) else {
            continue;
        };
        let mut hops: Vec<PeerId> = s
            .peers
            .iter()
            .filter(|(id, p)| {
                **id != far && p.phase.is_live() && !p.stranger && !t.tried.contains(id)
            })
            .map(|(id, _)| *id)
            .filter(|h| share_a_lobby(&s.lobbies, *h, far))
            .collect();
        if hops.len() > 1 {
            let order = super::by_standing(
                s.peers
                    .iter()
                    .map(|(id, p)| (p.trust, p.relayed, p.joined, *id)),
            );
            hops.sort_by_key(|h| order.iter().position(|o| o == h));
        }
        let Some(t) = s.relay.tries.get_mut(&far) else {
            continue;
        };
        let Some(&hop) = hops.first() else {
            if t.tried.is_empty() {
                (inner.log)(&format!("lan peer {far}: no player to reach it through"));
            }
            t.phase = TryPhase::Cooldown { since: now };
            continue;
        };
        if s.relay.ends.len() >= ENDS_MAX {
            continue;
        }
        let (Some(far_peer), Some(hop_peer)) = (s.peers.get(&far), s.peers.get(&hop)) else {
            t.phase = TryPhase::Cooldown { since: now };
            continue;
        };
        let (ours, theirs) = far_peer.conn.nonces;
        let far_trust = far_peer.trust;
        let far_key = far_peer.conn.key;
        let far_name = far_peer.name.clone();
        let hop_trust = hop_peer.trust;
        t.tried.push(hop);
        let listener = match TcpListener::bind((Ipv4Addr::LOCALHOST, 0)) {
            Ok(l) => l,
            Err(e) => {
                (inner.log)(&format!("lan relay to {far}: no listener: {e}"));
                t.phase = TryPhase::Cooldown { since: now };
                continue;
            }
        };
        let stream = u64::from_le_bytes(PeerId::random().0[..8].try_into().unwrap_or_default());
        t.phase = TryPhase::Probing {
            hop,
            stream,
            since: now,
        };
        let key = (hop, far, stream);
        let (tx, rx) = mpsc::channel();
        let queued = Arc::new(AtomicUsize::new(0));
        // Our half of the key exchange, and the connection we lost (both handshake
        // numbers, ours first): the far end's answer keys the connection.
        let mine = Ephemeral::new();
        let sig = inner.key.sign_relay(&offer_transcript(
            &inner.game,
            me,
            far,
            stream,
            &mine.blob,
            (&ours, &theirs),
        ));
        let mut offer = Vec::with_capacity(OFFER_LEN);
        offer.push(OFFER);
        offer.extend_from_slice(&mine.blob);
        offer.extend_from_slice(&ours);
        offer.extend_from_slice(&theirs);
        offer.extend_from_slice(&sig);
        s.send_to(
            hop,
            &Msg::Relay {
                stream,
                from: me,
                to: far,
                data: offer,
            },
        );
        s.relay.ends.insert(
            key,
            End {
                tx,
                queued: queued.clone(),
                crypt: Crypt::Offered(mine),
            },
        );
        let trust = worse(far_trust, hop_trust);
        let fp = (trust == Trust::Public).then(|| public::fingerprint(&far_key));
        let name = far_name;
        if let Ok(addr) = listener.local_addr() {
            register(inner, addr, far, name, trust, fp);
        }
        (inner.log)(&format!("lan peer {far}: connecting through {hop}"));
        starts.push(Start {
            far,
            key,
            listener,
            rx,
            queued,
        });
    }
    starts
}

/// Tells the engine what a relayed connection's loopback end is before the mesh
/// handshakes on it.
fn register(
    inner: &Inner,
    mesh: SocketAddr,
    far: PeerId,
    name: String,
    trust: Trust,
    key: Option<String>,
) {
    inner.register_tunnel(
        mesh,
        inet::Tunnel {
            id: far,
            public: trust == Trust::Public,
            key,
            name,
        },
        Some(trust),
    );
}

fn unregister(inner: &Inner, mesh: SocketAddr) {
    if let Some(e) = inner.tunnels.lock().get_mut(&mesh) {
        e.down.get_or_insert_with(Instant::now);
    }
}

/// Our side of a relayed connection we started: the mesh dials our listener, and what it
/// says goes to the player in between.
pub(super) fn start(this: Weak<Inner>, mesh: &crate::mesh::Mesh, st: Start) {
    let key = st.key;
    let Ok(addr) = st.listener.local_addr() else {
        closed(&this, key, SocketAddr::from((Ipv4Addr::LOCALHOST, 0)));
        return;
    };
    // Only our own mesh may come to this listener (see `own`).
    let own = crate::own::tcp(addr.port());
    mesh.dial_local(addr.port(), st.far);
    let this_spawn = this.clone();
    if thread::Builder::new()
        .name("peerparty-relay".into())
        .spawn(move || {
            let _own = own;
            match crate::accept_with_deadline(&st.listener, RELAY_TRY) {
                Some(tcp) => pump(this_spawn, key, addr, tcp, st.rx, st.queued),
                None => closed(&this_spawn, key, addr),
            }
        })
        .is_err()
    {
        closed(&this, key, addr);
    }
}

/// The far end of a relayed connection reached us: our mesh takes it as it takes an
/// internet tunnel's. Returns `false` if the relay thread could not be spawned (the
/// caller holds `inner.state` locked and must clean up under that lock instead of
/// calling `closed`).
fn answer(
    this: Weak<Inner>,
    key: EndKey,
    trust: Trust,
    fp: Option<String>,
    name: String,
    rx: Receiver<Vec<u8>>,
    queued: Arc<AtomicUsize>,
) -> bool {
    thread::Builder::new()
        .name("peerparty-relay".into())
        .spawn(move || {
            let unreg = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
            let Some(inner) = this.upgrade() else {
                return;
            };
            let Some(port) = inner.mesh_port.get().copied() else {
                drop(inner);
                closed(&this, key, unreg);
                return;
            };
            let tcp = TcpStream::connect_timeout(
                &SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
                Duration::from_secs(2),
            );
            let Ok(tcp) = tcp else {
                drop(inner);
                closed(&this, key, unreg);
                return;
            };
            let Ok(addr) = tcp.local_addr() else {
                drop(inner);
                closed(&this, key, unreg);
                return;
            };
            register(&inner, addr, key.1, name, trust, fp);
            drop(inner);
            pump(this, key, addr, tcp, rx, queued);
        })
        .is_ok()
}

/// Carries a relayed connection between our mesh's loopback socket and the player in
/// between, until either side ends.
fn pump(
    this: Weak<Inner>,
    key: EndKey,
    addr: SocketAddr,
    tcp: TcpStream,
    rx: Receiver<Vec<u8>>,
    queued: Arc<AtomicUsize>,
) {
    let _ = tcp.set_nodelay(true);
    let Ok(mut writer) = tcp.try_clone() else {
        let _ = tcp.shutdown(std::net::Shutdown::Both);
        closed(&this, key, addr);
        return;
    };
    if thread::Builder::new()
        .name("peerparty-relay-in".into())
        .spawn(move || {
            let mut first = HelloRewriter::default();
            while let Ok(data) = rx.recv() {
                queued.fetch_sub(end_queue_charge(data.len()), Ordering::Relaxed);
                let Ok(out) = first.no_udp(&data) else { break };
                if writer.write_all(out.as_deref().unwrap_or(&data)).is_err() {
                    break;
                }
            }
            // Ended (or refused) from the far side: our mesh sees the connection close.
            let _ = writer.shutdown(std::net::Shutdown::Both);
        })
        .is_err()
    {
        let _ = tcp.shutdown(std::net::Shutdown::Both);
        closed(&this, key, addr);
        return;
    }
    let mut reader = tcp;
    let mut buf = vec![0u8; CHUNK];
    'read: loop {
        let n = match reader.read(&mut buf) {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        let Some(chunk) = buf.get(..n) else {
            break;
        };
        let Some(inner) = this.upgrade() else { break };
        let mut s = inner.state.lock();
        loop {
            match out(&inner, &mut s, key, chunk) {
                Out::Sent => break,
                // Woken when the far end's answer keys the connection or the engine ticks
                // (`Inner::wake`); the player in between's queue draining says nothing, so
                // that is looked at again after WAIT_AT_MOST.
                Out::Wait => s = s.wait_timeout(&inner.wake, WAIT_AT_MOST),
                Out::Closed => break 'read,
            }
        }
    }
    let _ = reader.shutdown(std::net::Shutdown::Both);
    closed(&this, key, addr);
}

enum Out {
    Sent,
    Wait,
    Closed,
}

/// Sends bytes of our mesh's side, sealed, once the far end has answered.
fn out(inner: &Inner, s: &mut State, key: EndKey, data: &[u8]) -> Out {
    let Some(end) = s.relay.ends.get_mut(&key) else {
        return Out::Closed;
    };
    let Crypt::Keyed { keys, sent, .. } = &mut end.crypt else {
        return Out::Wait;
    };
    let (hop, far, stream) = key;
    let Some(p) = s.peers.get_mut(&hop) else {
        return Out::Closed;
    };
    if !p.phase.is_live() || p.conn.queued_bytes() > BACKLOG {
        return Out::Wait;
    }
    let mut sealed = Vec::with_capacity(1 + data.len() + 16);
    sealed.push(DATA);
    sealed.extend_from_slice(&keys.seal(*sent, &stream.to_le_bytes(), data));
    *sent += 1;
    p.post(&Msg::Relay {
        stream,
        from: inner.me,
        to: far,
        data: sealed,
    });
    Out::Sent
}

/// Our side of a relayed connection ended: the player in between hears it.
fn closed(this: &Weak<Inner>, key: EndKey, addr: SocketAddr) {
    let Some(inner) = this.upgrade() else { return };
    unregister(&inner, addr);
    let mut s = inner.state.lock();
    if s.relay.ends.remove(&key).is_some() {
        let (hop, far, stream) = key;
        s.send_to(
            hop,
            &Msg::RelayEnd {
                stream,
                from: inner.me,
                to: far,
            },
        );
    }
}
