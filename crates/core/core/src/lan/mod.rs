//! The engine: peers, lobbies and channels, driven by messages from the mesh and calls
//! from a front end. A front end calls `poll` from the game's own tick (EOS_Platform_Tick,
//! SteamAPI_RunCallbacks) and turns the events into its SDK's callbacks, so game code
//! only ever runs on the game's thread.
//!
//! Lobbies are owner-authoritative: the owner applies every change and sends the whole
//! lobby to every member, who diff it against what they had to raise join / leave /
//! update / promote events. A lost owner hands the lobby to the lowest remaining id when
//! host migration is on, otherwise the lobby closes.
//!
//! Channels are keyed by (peer, socket name) and open once both sides agree: one side
//! asks (by sending or accepting), the other accepts (or asks too). Data on a channel
//! the game hasn't agreed to is a request, not data.

use crate::sync::{Condvar, Mutex};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, OnceLock, Weak};
use std::thread;
use std::time::{Duration, Instant};

mod channel;
mod config;
mod inet_host;
mod lobby;
mod policy;
mod relay;
mod session;
mod sink;
#[cfg(test)]
mod tests;
mod types;

pub use channel::ChanState;
use channel::*;
use config::*;
pub use config::{Options, choose_internet, internet_wanted};
#[cfg(any(test, feature = "test-util"))]
pub use config::{TestIntervals, TestTiming};
use inet_host::*;
pub use lobby::JoinCheck;
use lobby::*;
use policy::*;
pub use policy::{
    ChannelKind, PUBLIC_VALUE_BYTES, PUBLIC_VALUE_BYTES_LONG, Trust, allow_longer_public_values,
};
use session::*;
pub(crate) use types::check_auth_ticket_bytes;
use types::*;
pub use types::{
    ChanInfo, CloseReason, Event, LobbyError, MemberStatus, Packet, SendResult, TICKET_LEN,
    TICKET_MAGIC,
};

use crate::id::{Identity, PeerId};
use crate::identity_key::{self, IdentityKey};
use crate::inet;
use crate::link::{Link, Standing};
use crate::lobby::{Attr, Lobby, Member, Query};
use crate::mesh::{self, Conn, Mesh, Sink};
use crate::wire::{JoinResult, Msg};

struct Inner {
    me: PeerId,
    name: String,
    slot: u32,
    server: bool,
    game: String,
    state: crate::sync::traced::Mutex<State>,
    /// Signalled (with `state`) when something a thread waiting on the state may want
    /// came: a relayed connection keyed, the engine's tick (`relay::pump`).
    wake: Condvar,
    log: fn(&str),
    /// Mesh connections that run through an internet tunnel, by their far end's
    /// (loopback) address: who's there and how far we trust them. No internet address.
    /// An entry outlives its tunnel (`down`) until the mesh connection on it is gone, so
    /// what's still draining off it keeps its trust.
    tunnels: Mutex<HashMap<SocketAddr, TunnelEntry>>,
    /// Voice and party chat with public players: off unless `PEERPARTY_PUBLIC_VOICE=1`
    /// (the launcher's "Voice chat with strangers" setting) or `set_public_voice`.
    public_voice: std::sync::atomic::AtomicBool,
    /// (peer, socket) pairs whose dropped traffic has been logged: each once.
    drop_logged: Mutex<HashSet<(PeerId, String)>>,
    /// Ourselves, for the threads of connections through other players (`relay`).
    this: OnceLock<Weak<Inner>>,
    /// This engine's session (see `link`), and how long a dropped peer keeps its place.
    session: u64,
    grace: Duration,
    /// Copies of our game heard speaking another wire version, their version, and when
    /// last (see `Lan::other_versions`).
    versions: Mutex<HashMap<PeerId, (u16, Instant)>>,
    /// The identity, whose slot lock lasts as long as the engine or until the game
    /// starts exiting (`Lan::release_slot`).
    identity: Mutex<Option<Identity>>,
    /// Peers whose connections are refused (`Lan::sever`, tests only).
    #[cfg(any(test, feature = "test-util"))]
    severed: Mutex<HashSet<PeerId>>,
    /// Our mesh's listening port, for relayed connections that reach us (`relay`), and
    /// whether we start and carry them at all (always, but in tests).
    mesh_port: OnceLock<u16>,
    relaying: bool,
    /// Our identity key: a relayed connection's offer and answer are signed with it.
    key: Arc<IdentityKey>,
    /// Peers whose dropped connection we don't notice (`Lan::sever_unnoticed`, tests).
    #[cfg(any(test, feature = "test-util"))]
    unnoticed: Mutex<HashSet<PeerId>>,
}

/// A handle to the LAN engine. Cheap to clone.
#[derive(Clone)]
pub struct Lan {
    inner: Arc<Inner>,
    mesh: Arc<Mesh>,
    port: u16,
    net: Arc<NetSide>,
}

static GLOBAL: OnceLock<Lan> = OnceLock::new();

/// Errors returned when blocking or unblocking a public player.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BlockError {
    /// Public sessions are disabled.
    #[error("public sessions are off")]
    PublicOff,
    /// The target peer is not currently connected.
    #[error("{0} isn't connected")]
    NotConnected(PeerId),
    /// The target peer is not connected as a public player.
    #[error("{0} isn't a public player")]
    NotPublicPlayer(PeerId),
    /// The connected public player has no recorded public key fingerprint.
    #[error("no key")]
    NoKey,
    /// Persisting the blocklist update failed.
    #[error("{0}")]
    Store(String),
}

impl Lan {
    /// The process-wide engine, started on first use. Front ends in one process share
    /// it; the first one's game key wins. `server`: this process is a dedicated server,
    /// which takes a server identity slot (`Identity::claim_server`), not a player's.
    pub fn global(game: &str, server: bool, log: fn(&str)) -> io::Result<Lan> {
        if let Some(lan) = GLOBAL.get() {
            return Ok(lan.clone());
        }
        // One starts at a time: two first callers at once would each bind the ports and
        // claim an identity slot, and the one not kept would hold them for good.
        static STARTING: Mutex<()> = Mutex::new(());
        let _starting = STARTING.lock();
        if let Some(lan) = GLOBAL.get() {
            return Ok(lan.clone());
        }
        let identity = if server {
            Identity::claim_server_for(&Identity::default_dir(), game)
        } else {
            Identity::claim_for(&Identity::default_dir(), game)
        };
        let lan = Lan::start_with(Options::from_env(game, identity, log), internet_wanted())?;
        Ok(GLOBAL.get_or_init(|| lan).clone())
    }

    /// Starts the LAN engine with the given options and internet play enabled.
    pub fn start(opts: Options) -> io::Result<Lan> {
        Lan::start_with(opts, true)
    }

    /// `start`, with internet play (the room and public sessions in `opts`) switched on
    /// or not to begin with; `set_internet` switches it later.
    pub fn start_with(opts: Options, internet_on: bool) -> io::Result<Lan> {
        let inner = Arc::new(Inner {
            me: opts.identity.id,
            name: opts.identity.name.clone(),
            slot: opts.identity.slot,
            server: opts.identity.server,
            game: opts.game.clone(),
            state: crate::sync::traced::Mutex::new(
                "lan.state",
                State {
                    me: Some(opts.identity.id),
                    ..State::default()
                },
            ),
            wake: Condvar::new(),
            log: opts.log,
            tunnels: Mutex::new(HashMap::new()),
            public_voice: std::sync::atomic::AtomicBool::new(
                opts.public_voice.unwrap_or_else(Env::public_voice),
            ),
            drop_logged: Mutex::new(HashSet::new()),
            this: OnceLock::new(),
            session: u64::from_le_bytes(PeerId::random().0[..8].try_into().unwrap_or_default()) | 1,
            grace: test_intervals().link_grace.unwrap_or(LINK_GRACE),
            versions: Mutex::new(HashMap::new()),
            identity: Mutex::new(None),
            #[cfg(any(test, feature = "test-util"))]
            severed: Mutex::new(HashSet::new()),
            mesh_port: OnceLock::new(),
            relaying: test_intervals().relay.unwrap_or(true),
            key: opts.identity.key.clone(),
            #[cfg(any(test, feature = "test-util"))]
            unnoticed: Mutex::new(HashSet::new()),
        });
        let _ = inner.this.set(Arc::downgrade(&inner));
        let key = opts.identity.key.clone();
        let intervals = test_intervals();
        let mesh = mesh::start(
            mesh::Config {
                game: opts.game,
                me: opts.identity.id,
                key: key.clone(),
                name: opts.identity.name.clone(),
                discovery_port: opts.discovery_port,
                extra_targets: opts.extra_targets,
                lan_discovery: std::sync::atomic::AtomicBool::new(opts.lan_discovery),
                handshake_timeout: intervals.handshake.unwrap_or(mesh::HANDSHAKE_TIMEOUT),
                lan_upgrade_every: intervals
                    .lan_upgrade_every
                    .unwrap_or(mesh::LAN_UPGRADE_EVERY),
            },
            inner.clone(),
        )?;
        let port = mesh.port;
        let _ = inner.mesh_port.set(port);
        let mesh = Arc::new(mesh);
        if !opts.lan_discovery {
            (inner.log)("lan discovery off: only internet peers");
        }
        // Room and public handshakes are signed with this player's one key, the key
        // the id is the hash of: whatever key a config came with, the id wouldn't be its.
        let room_cfg = opts.internet.map(|mut cfg| {
            cfg.room_key = Some(key.clone());
            apply_test_intervals(&mut cfg, intervals);
            cfg
        });
        let public_cfg = opts.public.map(|mut cfg| {
            cfg.public
                .get_or_insert_with(inet::public::PublicCfg::standard)
                .key = Some(key.clone());
            apply_test_intervals(&mut cfg, intervals);
            cfg
        });
        let net = Arc::new(NetSide {
            room_cfg,
            public_cfg,
            room: Mutex::new(None),
            public: Mutex::new(None),
            on: std::sync::atomic::AtomicBool::new(false),
            switching: Mutex::new(()),
        });
        // The identity's slot lock lives as long as the engine.
        *inner.identity.lock() = Some(opts.identity);
        (inner.log)(&format!(
            "lan started id={} name={} game={} tcp={port}",
            inner.me, inner.name, inner.game
        ));
        let lan = Lan {
            inner,
            mesh,
            port,
            net,
        };
        if internet_on {
            lan.internet_up(false);
        } else if lan.internet_configured() {
            (lan.inner.log)(
                "internet play is switched off: local network only until it's switched on",
            );
        }
        Ok(lan)
    }

    /// Returns this copy's `PeerId`.
    pub fn me(&self) -> PeerId {
        self.inner.me
    }

    /// Returns this copy's display name.
    pub fn name(&self) -> &str {
        &self.inner.name
    }

    /// Which of this PC's identity slots we took: 0 for the first copy running here.
    /// A dedicated server's slots are apart from players' (`server`).
    pub fn slot(&self) -> u32 {
        self.inner.slot
    }

    /// Whether this copy is a dedicated server (its identity is a server slot's).
    pub fn server(&self) -> bool {
        self.inner.server
    }

    /// Returns the local TCP port the mesh listener is bound to.
    pub fn tcp_port(&self) -> u16 {
        self.port
    }

    /// Lists currently connected peers as `(PeerId, display_name)` pairs.
    pub fn peers(&self) -> Vec<(PeerId, String)> {
        let s = self.inner.state.lock();
        s.peers
            .iter()
            .map(|(id, p)| (*id, p.name.clone()))
            .collect()
    }

    /// Every peer, the one that speaks for an address first: the most trusted (the LAN,
    /// then a room, then public sessions), and of those the one that has been here
    /// longest. Two peers can share a stand-in address (`crate::redact::stand_in`); a
    /// newcomer, or a stranger, then doesn't take it from the peer that had it.
    pub fn peers_by_standing(&self) -> Vec<PeerId> {
        let s = self.inner.state.lock();
        by_standing(
            s.peers
                .iter()
                .map(|(id, p)| (p.trust, p.relayed, p.joined, *id)),
        )
    }

    /// Returns the display name of `id`, or `None` if not connected.
    pub fn peer_name(&self, id: PeerId) -> Option<String> {
        if id == self.inner.me {
            return Some(self.inner.name.clone());
        }
        let s = self.inner.state.lock();
        s.peers.get(&id).map(|p| p.name.clone())
    }

    /// The address games are told a peer is at: its LAN IP, or for a peer that came
    /// through an internet tunnel, a stable stand-in from a reserved range (never its
    /// internet address, which games couldn't reach directly anyway and might show).
    /// Fixed for as long as the peer stays: a peer that moves to the LAN keeps its
    /// stand-in here (games key players by it); `peer_direct_ip` has the LAN address.
    pub fn peer_ip(&self, id: PeerId) -> Option<IpAddr> {
        self.inner.state.lock().peers.get(&id).map(|p| p.shown)
    }

    /// The peer's LAN address when its live connection is on the LAN (what a game can
    /// open its own socket to); `None` through an internet tunnel or when not connected.
    pub fn peer_direct_ip(&self, id: PeerId) -> Option<IpAddr> {
        let conn = Sink::conn(&*self.inner, id)?;
        (self.inner.tunnel(&conn).is_none()).then(|| conn.addr.ip())
    }

    /// The address to give a game for reaching this peer's servers: its LAN address when
    /// it's on the LAN, else its stand-in (the typed-IP forwarder carries traffic sent
    /// there through the tunnel). What EOS host addresses, Steam server lists, Unity
    /// Relay join codes and Photon all hand out.
    pub fn game_address(&self, id: PeerId) -> Option<IpAddr> {
        self.peer_direct_ip(id).or_else(|| self.peer_ip(id))
    }

    /// Whether a game-side address is this peer's: its `peer_ip` or `peer_direct_ip`.
    pub fn peer_has_ip(&self, id: PeerId, ip: IpAddr) -> bool {
        self.peer_ip(id) == Some(ip) || self.peer_direct_ip(id) == Some(ip)
    }

    /// Players on our network whose beacons we hear but whose LAN port never answers:
    /// three or more dials in a row timed out, the last in the past minute, and we have
    /// no connection to them any other way. Most often their firewall drops PeerParty's
    /// connections (ours can't stop our own dials out).
    pub fn unreachable(&self) -> Vec<PeerId> {
        self.mesh
            .upgrades
            .timed_out(3, Duration::from_secs(60))
            .into_iter()
            .map(|(p, _)| p)
            .filter(|p| !Sink::knows(&*self.inner, *p))
            .collect()
    }

    /// Copies of this game heard lately that run another PeerParty, which can't play with
    /// this one: for each, whether its version is newer than ours. The overlay says so,
    /// rather than the player wondering why a friend never shows up.
    pub fn other_versions(&self) -> Vec<bool> {
        let v = self.inner.versions.lock();
        v.values()
            .filter(|(_, at)| at.elapsed() < OTHER_VERSION_FOR)
            .map(|(version, _)| *version > crate::wire::VERSION)
            .collect()
    }

    /// Cuts the live connection to a peer, as a network failure would (tests).
    #[doc(hidden)]
    pub fn cut_connection(&self, id: PeerId) {
        if let Some(c) = Sink::conn(&*self.inner, id) {
            c.close();
        }
    }

    /// Cuts the connection to a peer and refuses every new one with it, as a link that
    /// stays broken (tests: the rest of the mesh still connects).
    #[cfg(any(test, feature = "test-util"))]
    #[doc(hidden)]
    pub fn sever(&self, id: PeerId) {
        self.inner.severed.lock().insert(id);
        self.cut_connection(id);
    }

    /// `sever`, but our side doesn't notice the connection is gone: it stays the
    /// peer's connection, as a link that dies without a word can for a while (tests).
    #[cfg(any(test, feature = "test-util"))]
    #[doc(hidden)]
    pub fn sever_unnoticed(&self, id: PeerId) {
        self.inner.unnoticed.lock().insert(id);
        self.sever(id);
    }

    /// Lets a peer `sever` cut off connect again (tests).
    #[cfg(any(test, feature = "test-util"))]
    #[doc(hidden)]
    pub fn mend(&self, id: PeerId) {
        self.inner.severed.lock().remove(&id);
        self.inner.unnoticed.lock().remove(&id);
    }

    /// Whether we reach a peer only through another player (see `relay`).
    pub fn peer_is_relayed(&self, id: PeerId) -> bool {
        Sink::conn(&*self.inner, id).is_some_and(|c| self.inner.relayed(&c))
    }

    /// Whether a peer's connection runs through an internet tunnel: a room or public
    /// session, or another player who is one. A LAN player reached through another LAN
    /// player (`relay`) is still on the LAN.
    pub fn peer_is_internet(&self, id: PeerId) -> bool {
        Sink::conn(&*self.inner, id).is_some_and(|c| self.inner.internet(&c))
    }

    /// How a peer reaches us (`None`: not connected).
    pub fn peer_trust(&self, id: PeerId) -> Option<Trust> {
        Sink::conn(&*self.inner, id).map(|c| self.inner.trust(&c))
    }

    /// This player's signature over `msg` for `context` (a front end's own name for what
    /// it signs), with the public key it checks against, the key our id is the hash of.
    /// Nothing PeerParty itself signs can be made this way (see `IdentityKey::sign_bytes`).
    pub fn sign_bytes(
        &self,
        context: &str,
        msg: &[u8],
    ) -> ([u8; identity_key::KEY_LEN], [u8; identity_key::SIG_LEN]) {
        (
            self.inner.key.public(),
            self.inner.key.sign_bytes(context, msg),
        )
    }

    /// Whether `sig` is `sign_bytes(context, msg)` by the player `claimed`: `key` must be
    /// the key its id is the hash of, and the signature that key's.
    pub fn verify_bytes(
        claimed: PeerId,
        key: &[u8; identity_key::KEY_LEN],
        context: &str,
        msg: &[u8],
        sig: &[u8; identity_key::SIG_LEN],
    ) -> bool {
        PeerId::of_key(key) == claimed && identity_key::verify_bytes(key, context, msg, sig)
    }

    /// The proof PeerParty adds to a game's sign-in ticket (Steam's auth tickets): this
    /// player's public key, a fresh number and the key's signature over it
    /// (TICKET_LEN bytes, starting with TICKET_MAGIC). `check_auth_ticket` on another PC
    /// says whose ticket it is: no player can sign in as another.
    pub fn auth_ticket(&self) -> Option<Vec<u8>> {
        let key = self.inner.identity.lock().as_ref().map(|i| i.key.clone())?;
        let nonce: [u8; 16] = crate::crypto::random_array();
        // Not bound to the game's key: a dedicated server is often another app id
        // than its game's, and checks its players' tickets all the same.
        let sig = key.sign_ticket("", &nonce);
        let mut t = Vec::with_capacity(TICKET_LEN);
        t.extend_from_slice(TICKET_MAGIC);
        t.extend_from_slice(&key.public());
        t.extend_from_slice(&nonce);
        t.extend_from_slice(&sig);
        Some(t)
    }

    /// Whose a sign-in ticket is: None when it carries no proof of PeerParty's; else
    /// whether the proof holds and is `claimed`'s. Checks the exact suffix first, then
    /// scans backwards (bounded) for a cryptographically valid `TICKET_MAGIC` block in
    /// case the game passed a fixed-size/zero-padded buffer or appended trailing bytes.
    pub fn check_auth_ticket(&self, ticket: &[u8], claimed: PeerId) -> Option<bool> {
        check_auth_ticket_bytes(ticket, claimed)
    }

    /// A public player's key fingerprint.
    pub fn peer_key(&self, id: PeerId) -> Option<String> {
        Sink::conn(&*self.inner, id)
            .and_then(|c| self.inner.tunnel(&c))
            .and_then(|t| t.key)
    }

    /// Blocks a public player: on the block list (by key, so it stays blocked), and
    /// disconnected. Returns its fingerprint.
    pub fn block_peer(&self, id: PeerId) -> Result<String, BlockError> {
        let Some(p) = self.net.public() else {
            return Err(BlockError::PublicOff);
        };
        let Some(conn) = Sink::conn(&*self.inner, id) else {
            return Err(BlockError::NotConnected(id));
        };
        let Some(t) = self.inner.tunnel(&conn).filter(|t| t.public) else {
            return Err(BlockError::NotPublicPlayer(id));
        };
        let fp = t.key.clone().ok_or(BlockError::NoKey)?;
        p.block(&fp, &t.name)
            .map_err(|e| BlockError::Store(e.to_string()))?;
        if let Some(p) = self.inner.state.lock().peers.get_mut(&id) {
            p.bye = true;
        }
        conn.close();
        (self.inner.log)(&format!("lan blocked public player {id} ({fp})"));
        Ok(fp)
    }

    /// Takes a public player off the block list again (the overlay's Undo), by the
    /// fingerprint `block_peer` gave. Whether it was on the list.
    pub fn unblock(&self, fp: &str) -> Result<bool, BlockError> {
        let Some(p) = self.net.public() else {
            return Err(BlockError::PublicOff);
        };
        let removed = p
            .unblock(fp)
            .map_err(|e| BlockError::Store(e.to_string()))?;
        (self.inner.log)(&format!("lan unblocked public player {fp}"));
        Ok(removed)
    }

    /// Lets this copy's identity slot go, for a game that is exiting: started again
    /// straight away, it finds its slot free and is the same player (core's id.rs).
    /// Never blocks.
    pub fn release_slot(&self) {
        if let Some(mut id) = self.inner.identity.try_lock() {
            id.take();
        }
    }

    /// Deletes the routers' port mappings: for a game that's exiting.
    pub fn release_port_maps(&self) {
        // try_lock: never blocks a game that's exiting (a switch in progress keeps its own).
        for m in [&self.net.room, &self.net.public] {
            if let Some(g) = m.try_lock()
                && let Some(i) = g.as_ref()
            {
                i.release_port_map();
            }
        }
    }

    /// Stops discovery and drops every connection. Peers see us leave, at once: they're
    /// told it's for good.
    pub fn shutdown(&self) {
        self.net
            .on
            .store(false, std::sync::atomic::Ordering::Relaxed);
        for i in [self.net.room.lock().take(), self.net.public.lock().take()]
            .into_iter()
            .flatten()
        {
            i.stop();
        }
        self.mesh.stop();
        let (peers, priors): (Vec<Arc<Conn>>, Vec<Arc<Conn>>) = {
            let mut s = self.inner.state.lock();
            for p in s.peers.values_mut() {
                p.bye = true;
            }
            let peers = s
                .peers
                .values()
                .filter(|p| p.connected())
                .map(|p| p.conn.clone())
                .collect();
            let priors = s
                .peers
                .values()
                .flat_map(|p| p.prior.iter().filter(|x| !x.done).map(|x| x.conn.clone()))
                .collect();
            relay::shutdown(&mut s);
            (peers, priors)
        };
        self.inner.wake.notify_all();
        // Leaving for good: peers drop us at once rather than wait for us (LINK_GRACE).
        for c in peers {
            c.bye();
        }
        for c in priors {
            c.close();
        }
    }

    /// Times out searches and joins. Call it every frame, before `poll`.
    pub fn tick(&self) {
        let (starts, gave_up) = self.tick_locked();
        // What waited on a gap given up on goes now, in order.
        for peer in gave_up {
            self.inner.release_gap(peer);
        }
        self.inner.wake.notify_all();
        // Connections through other players, dialed now the state is free.
        for st in starts {
            relay::start(Arc::downgrade(&self.inner), &self.mesh, st);
        }
    }

    /// The engine's tick under the lock: the connections through other players to dial,
    /// and the peers whose gap in their messages was given up on (`Inner::release_gap`).
    fn tick_locked(&self) -> (Vec<relay::Start>, Vec<PeerId>) {
        let now = Instant::now();
        let mut gave_up = Vec::new();
        let mut s = self.inner.state.lock();
        s.forget_closed_unread(now);
        for line in s.traffic_report(now) {
            (self.inner.log)(&line);
        }
        relay::drain(&self.inner, &mut s);
        let starts = relay::tick(&self.inner, &mut s, now);
        // Connections a peer moved off and never finished (MOVE_WAIT): retired, and what
        // they held back is delivered.
        let unfinished: Vec<PeerId> = s
            .peers
            .iter_mut()
            .filter_map(|(id, p)| {
                let mut any = false;
                for x in p.prior.iter_mut().filter(|x| !x.done && x.retire_at <= now) {
                    x.done = true;
                    x.conn.retire();
                    any = true;
                }
                any.then_some(*id)
            })
            .collect();
        for id in unfinished {
            (self.inner.log)(&format!(
                "lan peer {id} didn't finish its old connection in {}s: retired it",
                MOVE_WAIT.as_secs()
            ));
            s.release(self.inner.me, id);
        }
        // Peers whose connection dropped and that didn't come back in time (or had more
        // waiting for them than is kept), and acknowledgements of what came quietly.
        let expired: Vec<PeerId> = s
            .peers
            .iter()
            .filter(|(_, p)| {
                p.phase
                    .grace_until()
                    .is_some_and(|t| t <= now || p.link.overfull())
            })
            .map(|(id, _)| *id)
            .collect();
        for id in expired {
            if let Some(p) = s.peers.remove(&id) {
                p.conn.close();
                (self.inner.log)(&format!(
                    "lan peer {id} ({}) {}: it left",
                    p.name,
                    if p.link.overfull() {
                        "had more waiting for it than is kept while it was away".to_string()
                    } else {
                        format!("didn't come back within {}s", self.inner.grace.as_secs())
                    }
                ));
            }
            s.peer_lost(self.inner.me, id);
        }
        for (id, p) in &mut s.peers {
            if !p.phase.is_live() {
                continue;
            }
            if let Some(n) = p.link.ack_due(now) {
                p.conn.send(&Msg::Ack { recv: n });
            }
            // Messages lost on a connection that was cut while another carried later
            // ones: asked for again, and in the end given up on.
            match p.link.gap_due(now) {
                Some(crate::link::Gap::Ask(from)) => {
                    (self.inner.log)(&format!(
                        "lan peer {id} ({}): messages after {from} missing; asking for them again",
                        p.name
                    ));
                    p.conn.send(&Msg::Resend { from });
                }
                Some(crate::link::Gap::GaveUp(lost)) => {
                    (self.inner.log)(&format!(
                        "lan peer {id} ({}): {lost} message(s) lost for good",
                        p.name
                    ));
                    gave_up.push(*id);
                }
                None => {}
            }
        }
        // A public player's presence held back by its ration, once there's room.
        let late: Vec<(PeerId, Vec<(String, String)>)> = s
            .peers
            .iter_mut()
            .filter(|(_, p)| p.presence_late.is_some())
            .filter_map(|(id, p)| {
                if !p
                    .presences
                    .take(now, PUBLIC_PRESENCE_BURST, PUBLIC_PRESENCE_EVERY)
                {
                    return None;
                }
                p.presence_late.take().map(|kv| (*id, kv))
            })
            .collect();
        for (id, kv) in late {
            if s.presence.get(&id) != Some(&kv) {
                s.presence.insert(id, kv);
                s.events.push_back(Event::PresenceChanged(id));
            }
        }
        let expired: Vec<u64> = s
            .searches
            .iter()
            .filter(|(_, q)| q.deadline <= now)
            .map(|(id, _)| *id)
            .collect();
        for id in expired {
            s.finish_search(id);
        }
        s.answer_waiting_joins(self.inner.me, now);
        s.handed.retain(|_, (_, until)| *until > now);
        s.relayed_checks.retain(|(_, _, until)| *until > now);
        // Owners lost with nobody saying they are still there: elected away from now.
        let due: Vec<(String, PeerId)> = s
            .owner_checks
            .iter()
            .filter(|(_, (_, until))| *until <= now)
            .map(|(id, (owner, _))| (id.clone(), *owner))
            .collect();
        for (id, owner) in due {
            s.owner_checks.remove(&id);
            // Back meanwhile (a new session): asked whether we're still in its lobby,
            // once. One that restarted in between hasn't got it any more, and says
            // nothing: then it's gone as far as the lobby goes.
            if s.peers.get(&owner).is_some_and(Peer::connected) && s.owners_asked.insert(id.clone())
            {
                s.send_to(
                    owner,
                    &Msg::OwnerCheck {
                        lobby: id.clone(),
                        owner,
                    },
                );
                s.owner_checks.insert(id, (owner, now + OWNER_CHECK_WAIT));
                continue;
            }
            s.owners_asked.remove(&id);
            s.owner_gone(self.inner.me, id, owner);
        }
        s.send_owed_casts(now);
        // Joins by id not everyone answered: settled with what came.
        let due: Vec<String> = s
            .by_id
            .iter()
            .filter(|(id, b)| b.until.is_some_and(|u| u <= now) || !s.joins.contains_key(*id))
            .map(|(id, _)| id.clone())
            .collect();
        for id in due {
            if let Some((from, state)) = s.settle_by_id(&id) {
                s.handle(self.inner.me, from, state, true);
            }
        }
        let late: Vec<String> = s
            .joins
            .iter()
            .filter(|(_, d)| **d <= now)
            .map(|(id, _)| id.clone())
            .collect();
        for id in late {
            s.joins.remove(&id);
            s.join_secrets.remove(&id);
            // The owner may have let us in and its answer be lost or late: it hears
            // that we aren't coming, or it keeps a member who never arrived.
            if let Some(held) = s.lobbies.remove(&id) {
                s.tell_left(&held.lobby);
            }
            s.events.push_back(Event::JoinDone {
                lobby: id,
                result: JoinResult::TimedOut,
            });
        }
        self.cut_closed_tunnels(&s, now);
        (starts, gave_up)
    }

    /// Drains all pending engine events since the previous call.
    pub fn poll(&self) -> Vec<Event> {
        let mut s = self.inner.state.lock();
        s.events.drain(..).collect()
    }

    // ---- presence and invites ----

    /// Replaces our presence (rich presence) and tells every peer.
    pub fn set_presence(&self, kv: Vec<(String, String)>) {
        let mut s = self.inner.state.lock();
        if s.my_presence == kv {
            return;
        }
        s.my_presence = kv.clone();
        s.post_all(&Msg::Presence { kv });
    }

    /// Returns this copy's current presence key-value pairs.
    pub fn my_presence(&self) -> Vec<(String, String)> {
        self.inner.state.lock().my_presence.clone()
    }

    /// A peer's last presence.
    pub fn presence(&self, peer: PeerId) -> Vec<(String, String)> {
        let s = self.inner.state.lock();
        s.presence.get(&peer).cloned().unwrap_or_default()
    }

    /// Asks `to` (or every peer) to join us. Returns how many peers it went to.
    pub fn invite(&self, to: Option<PeerId>, connect: &str, lobby: Option<&Lobby>) -> usize {
        let mut s = self.inner.state.lock();
        let msg = Msg::Invite {
            connect: connect.into(),
            lobby: lobby.map(|l| l.public_view()),
        };
        let mut n = 0;
        for (id, p) in &mut s.peers {
            // "Invite everyone" means everyone we know, not strangers.
            if to.is_none() && p.trust == Trust::Public {
                continue;
            }
            if to.is_none_or(|t| t == *id) {
                p.post(&msg);
                n += 1;
            }
        }
        // An invite to one player is the player's word that this one may come in.
        if let Some(p) = to.and_then(|t| s.peers.get_mut(&t)) {
            p.invited = Some(Instant::now());
        }
        n
    }

    /// Whether `peer` may be let into what isn't open to everyone (a voice room, say):
    /// always for a LAN or room player; for a public player only once we invited them
    /// or while they are in a lobby with us.
    pub fn knows(&self, peer: PeerId) -> bool {
        self.inner.state.lock().known(peer)
    }
}
