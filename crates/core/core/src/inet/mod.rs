//! Internet play without a server of ours: copies that share a room code find each other
//! through the public BitTorrent DHT, punch through their NATs with UDP, and carry the
//! ordinary LAN mesh connection through an encrypted tunnel.
//!
//! One UDP socket does all of it, told apart by the first byte: STUN answers (which public
//! address we have), DHT responses (bencoded dictionaries) and tunnel packets (`MAGIC`).
//!
//! Finding each other: every copy in a room announces itself under the room's DHT topic
//! for this hour and looks up who else did (see `code`), then sends handshake packets to
//! every address it found. Both sides doing that at once is what opens both NATs (UDP
//! hole punching). Addresses in `PEERPARTY_INET_PEERS` (a forwarded port, a VPN) are
//! punched the same way, with or without the DHT.
//!
//! The tunnel: a handshake keyed with the room code (`crypto`) gives a session; inside
//! it, a reliable stream (`stream`) carries the bytes of one mesh connection and
//! datagrams carry the mesh's UDP channel data. Rather than shuttling traffic through
//! loopback TCP/UDP sockets, the bridge attaches directly in-process to the local mesh
//! (`Host::attach_tunnel` / `Host::tunnel_dgram`), rewriting the peer's Hello on the way
//! so the wire protocol and security checks stay identical. A peer the LAN already reaches
//! gets no tunnel.
//!
//! Public sessions (`public`, opt-in): the same, in a room everyone shares, with each
//! player's own signing key in the handshake, a block list, and tighter limits.
//!
//! Internet addresses stay out of logs and status by default (`redact`).

mod bridge;
pub mod code;
mod config;
pub(crate) mod dgram_wire;
pub mod dht;
mod disc;
mod dispatch;
mod guard;
pub mod portmap;
mod probe;
pub mod public;
pub mod relay;
mod session;
mod shared;
pub mod stream;
pub mod stun;
#[cfg(any(test, feature = "test-util"))]
#[doc(hidden)]
pub mod testing;
#[cfg(test)]
mod tests;

use crate::sync::{Condvar, Mutex, RwLock};
use std::collections::{HashMap, HashSet};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, ToSocketAddrs, UdpSocket};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

/// Crate-level since they serve more than the internet layer; kept here too under their
/// old paths (`inet::crypto`, `inet::redact`).
pub use crate::{crypto, redact};
pub use bridge::{DirectControl, DirectTunnel, DirectWriter, PipeReader};
pub use code::RoomCode;
pub(crate) use probe::lan_ipv4;
pub use probe::{Probe, probe};
pub use relay::RelayServer;
pub use stun::Nat;

use bridge::{Bridge, PushError, peer_hello, start_bridge};
#[cfg(test)]
use bridge::{PipeHalf, PipeWriter};
#[cfg(test)]
use disc::{CAND_STALE, PUNCH_DHT_FOR, PUNCH_RETRY_FOR};
use disc::{
    Cand, Disc, MAX_CANDS, PUNCH_FOR, RelayState, disc_loop, kick_blocked, load_nodes, record_self,
    resolve, save_nodes,
};
use probe::portmap_loop;
use session::{
    ADVERT_EVERY, Act, ActBuf, BridgeState, Ctx, HEAD, MAGIC, Mode, PROTO, PeerInfo, Session,
    SessionSlot, T_CONFIRM, T_COOKIE, T_DATA, T_INIT, TxBatch, on_packet_into,
    on_packet_relayed_into, tick_sessions_into, usable_v6,
};
#[cfg(any(test, feature = "test-util"))]
use session::{CONFIRM_AD, COOKIE_LEN, F_ACK, F_ADDRS6, F_DGRAM, F_PING, F_PONG, F_SEG, head};
#[cfg(test)]
use session::{MAX_ALT, addrs6_frame, frames, on_packet};

use crate::hello::HelloRewriter;
use crate::id::PeerId;
pub use config::{Config, Host, PeerStatus, Status, Tunnel};
use crypto::{Ephemeral, Keys, Replay};
use dht::Dht;
#[cfg(test)]
use dispatch::RECV_BATCH;
use dispatch::{recv_loop, recv6_loop, run, tick_loop};
use guard::{
    AbuseGuard, ControlState, CookieJar, DUP_COOLDOWN, MappingUpdate, PunchLogKind, REJECT_COOLDOWN,
};
use shared::{Naps, PubState, RoomSig, Shared, Workers, spawn};
use stream::Stream;

const MAX_SESSIONS: usize = 32;
const TICK: Duration = Duration::from_millis(10);
/// How long `Inet::stop` waits for the layer's threads to end, at most.
const STOP_WAIT: Duration = Duration::from_secs(2);
/// Public sessions: fewer sessions, less buffering, and an inbound handshake that doesn't
/// finish soon is dropped (half-open sessions). One internet address can be a whole
/// household or LAN party behind one router, so the per-address limits are per player:
/// PUBLIC_PER_KEY sessions per verified key, PUBLIC_HALF_OPEN_PER_IP handshakes not yet
/// verified per address, and PUBLIC_PER_IP in all (PUBLIC_MAX_SESSIONS bounds it too).
const PUBLIC_MAX_SESSIONS: usize = 16;
const PUBLIC_PER_IP: usize = 32;
/// Public sessions: a first INIT from an address we have no session with gets a cookie
/// back (a MAC of that address, the INIT's key and the time, under a key that never
/// leaves this run), and nothing is kept for it. It gets a session when its INIT comes
/// again carrying the cookie, which only a sender that receives packets at that address
/// can do: made-up source addresses can't take the half-open slots, and what one gets
/// back is no bigger than what it sent. A cookie is good for one to two COOKIE_FORs
/// (an INIT goes out every second or faster while unanswered).
const COOKIE_FOR: Duration = Duration::from_secs(10);

/// The running internet layer. Dropping it doesn't stop it: call `stop`.
pub struct Inet {
    sh: Arc<Shared>,
}

/// The internet sockets' receive and send buffers (asked for; 64 KB by default on
/// Windows, a few dozen full packets).
const UDP_BUFFERS: i32 = 1 << 20;

impl Inet {
    /// Starts the internet layer sockets and background worker threads.
    pub fn start(cfg: Config, host: Arc<dyn Host>) -> io::Result<Inet> {
        let bind = if crate::loopback_only() {
            Ipv4Addr::LOCALHOST
        } else {
            Ipv4Addr::UNSPECIFIED
        };
        let sock = UdpSocket::bind((bind, cfg.port))?;
        sock.set_read_timeout(Some(Duration::from_millis(200)))?;
        // Every session's packets, the DHT's and STUN's share this socket.
        crate::sys::udp_buffers(&sock, UDP_BUFFERS);
        let local_port = sock.local_addr()?.port();
        let sock6 = if cfg.ipv6 {
            let b6 = if crate::loopback_only() {
                Ipv6Addr::LOCALHOST
            } else {
                Ipv6Addr::UNSPECIFIED
            };
            UdpSocket::bind((b6, local_port))
                .or_else(|_| UdpSocket::bind((b6, 0)))
                .ok()
                .filter(|s| s.set_read_timeout(Some(Duration::from_millis(200))).is_ok())
                .inspect(|s| crate::sys::udp_buffers(s, UDP_BUFFERS))
        } else {
            None
        };
        let now = Instant::now();
        let pubs = cfg.public.as_ref().map(|p| {
            let key = p
                .key
                .clone()
                .unwrap_or_else(|| Arc::new(public::IdentityKey::generate()));
            let fp = key.fingerprint();
            PubState {
                key,
                fp,
                blocked: p.blocked.clone(),
                pins: p.pins.clone(),
                friends: p.friends.clone(),
                friends_only: p.friends_only,
            }
        });
        let room_sig = pubs.is_none().then(|| RoomSig {
            key: cfg
                .room_key
                .clone()
                .unwrap_or_else(|| Arc::new(public::IdentityKey::generate())),
        });
        let name = match (&pubs, &cfg.public) {
            (Some(ps), Some(p)) => public::our_name(p.name.as_deref(), &ps.fp),
            _ => host.name(),
        };
        let me = PeerInfo {
            id: host.me(),
            game: host.game(),
            name,
        };
        let max_sessions = if pubs.is_some() {
            PUBLIC_MAX_SESSIONS
        } else {
            MAX_SESSIONS
        };
        let cached_nodes = load_nodes(&cfg.node_cache);
        let cached_count = cached_nodes.len();
        let mut dht = cfg.dht.then(|| Dht::new(Vec::new(), cached_nodes));
        if let Some(d) = &mut dht {
            d.allow_private = cfg.allow_private;
        }
        let mut own = vec![crate::own::udp(local_port)];
        if let Some(p) = sock6
            .as_ref()
            .and_then(|s| s.local_addr().ok())
            .map(|a| a.port())
        {
            own.push(crate::own::udp(p));
        }
        let room_id = cfg.room.room_id();
        let init_key = cfg.room.init_key();
        let relay_room_tag = relay::room_tag(&init_key, &room_id);
        let relay_token = relay::peer_token(&init_key, &me.id);
        let sh = Arc::new(Shared {
            _own: own,
            room_id,
            init_key,
            psk: cfg.room.psk(),
            disc: Mutex::new(Disc {
                dht,
                next_lookup: now,
                started: now,
                stun_servers: Vec::new(),
                stun_tx: HashMap::new(),
                stun_mapped: HashMap::new(),
                next_stun: now,
                cands: HashMap::new(),
                statics: Vec::new(),
                selves: HashSet::new(),
                banned: HashMap::new(),
                next_banned_expire: None,
                given_up: HashMap::new(),
                next_given_up_expire: None,
                next_cand_expire: None,
                next_resolve: now,
                next_save: now + Duration::from_secs(60),
                relay: RelayState::Unconfigured,
                relay_peers: HashMap::new(),
            }),
            cfg,
            host,
            sock,
            sock6,
            local_port,
            me,
            stop: AtomicBool::new(false),
            sessions: RwLock::new(HashMap::new()),
            alt_sessions: RwLock::new(HashMap::new()),
            workers: Arc::new(Workers::default()),
            naps: Naps::default(),
            pubs,
            max_sessions,
            abuse: Mutex::new(AbuseGuard::new()),
            control: Mutex::new(ControlState::default()),
            stop_mapping: AtomicBool::new(false),
            room_sig,
            cookie_jar: CookieJar::new(now, COOKIE_FOR),
            relay_addr_v4: AtomicU64::new(0),
            relay_room_tag,
            relay_token,
            nat_stride: AtomicI32::new(0),
        });
        if let Some(p) = &sh.pubs {
            sh.log(&format!(
                "public sessions: we are {} ({})",
                sh.me.name, p.fp
            ));
        }
        sh.log(&format!(
            "started: room {} udp {local_port}, ipv6 {}, dht {}, {} static peer(s)",
            sh.cfg.room.fingerprint(),
            sh.sock6
                .as_ref()
                .and_then(|s| s.local_addr().ok())
                .map_or("off".to_string(), |a| format!("udp {}", a.port())),
            if sh.cfg.dht {
                format!("on ({cached_count} cached node(s))")
            } else {
                "off".into()
            },
            sh.cfg.peers.len()
        ));
        if sh.cfg.dht && sh.cfg.early_lookup_every != disc::EARLY_LOOKUP_EVERY {
            sh.log(&format!(
                "dht: lookups every {:?} at first (a test's; {:?} normally)",
                sh.cfg.early_lookup_every,
                disc::EARLY_LOOKUP_EVERY
            ));
        }
        let inet = Inet { sh };
        // A thread that doesn't start stops the ones that did (and frees the ports).
        let started = (|| {
            let sh = &inet.sh;
            if sh.sock6.is_some() {
                spawn(sh, "peerparty-inet-recv6", |sh| recv6_loop(&sh))?;
            }
            spawn(sh, "peerparty-inet-recv", |sh| recv_loop(&sh))?;
            spawn(sh, "peerparty-inet-tick", |sh| tick_loop(&sh))?;
            spawn(sh, "peerparty-inet-disc", |sh| disc_loop(&sh))?;
            if sh.cfg.portmap {
                let weak = Arc::downgrade(sh);
                thread::Builder::new()
                    .name("peerparty-inet-portmap".into())
                    .spawn(move || portmap_loop(weak))?;
            }
            io::Result::Ok(())
        })();
        if let Err(e) = started {
            inet.stop();
            return Err(e);
        }
        Ok(inet)
    }

    /// Returns the local UDP port bound by this internet layer instance.
    pub fn local_port(&self) -> u16 {
        self.sh.local_port
    }

    /// Returns a redacted snapshot of the internet layer's current state.
    pub fn status(&self) -> Status {
        let mut st = Status {
            room: self.sh.cfg.room.fingerprint(),
            public_mode: self.sh.pubs.is_some(),
            identity: self.sh.pubs.as_ref().map(|p| p.fp.clone()),
            blocked: self.sh.pubs.as_ref().map_or(0, |p| p.blocked.len()),
            local_port: self.sh.local_port,
            ..Default::default()
        };
        {
            let d = self.sh.disc.lock();
            let mapped: Vec<SocketAddr> = d.stun_mapped.values().copied().collect();
            st.nat = Nat::classify(None, &mapped);
            st.nat_stride = Nat::stride(&mapped);
            st.relay_connected = d.relay.is_registered();
            st.public = mapped
                .first()
                .copied()
                .or(d.dht.as_ref().and_then(|x| x.external))
                .map(redact::own);
            if let Some(x) = &d.dht {
                st.dht_replies = x.replies;
                st.dht_nodes = x.good_nodes().len();
            }
            st.candidates = d.cands.len();
        }
        st.port_map = self.sh.control.lock().map_note.clone();
        let slots: Vec<Arc<SessionSlot>> = self.sh.sessions.read().values().cloned().collect();
        st.peers = slots
            .iter()
            .map(|slot| slot.inner.lock().status())
            .collect();
        st.peers.sort_by(|a, b| a.tag.cmp(&b.tag));
        st
    }

    /// Our public key's fingerprint (public sessions).
    pub fn identity(&self) -> Option<String> {
        self.sh.pubs.as_ref().map(|p| p.fp.clone())
    }

    /// Our name as public players see it.
    pub fn name(&self) -> &str {
        &self.sh.me.name
    }

    /// Puts a player on the block list and ends any session with it. Returns whether
    /// it's newly blocked; errors for a bad fingerprint or when not in public mode.
    pub fn block(&self, fp: &str, note: &str) -> io::Result<bool> {
        let Some(p) = &self.sh.pubs else {
            return Err(io::Error::other("not in public sessions"));
        };
        let added = p.blocked.add(fp, note)?;
        self.kick_blocked();
        Ok(added)
    }

    /// Takes a player off the block list, and forgives the addresses it was dropped
    /// from (so it can come back at once). Whether it was on the list.
    pub fn unblock(&self, fp: &str) -> io::Result<bool> {
        let Some(p) = &self.sh.pubs else {
            return Err(io::Error::other("not in public sessions"));
        };
        let removed = p.blocked.remove(fp)?;
        let norm = public::normalize_fingerprint(fp).unwrap_or_default();
        let addrs = self.sh.abuse.lock().unblock_fingerprint(&norm);
        self.sh.clear_dup_rejections();
        let now = Instant::now();
        if !addrs.is_empty() {
            let mut d = self.sh.disc.lock();
            for a in &addrs {
                d.banned.remove(a);
                // Punched again now, not when its schedule from before the block comes round
                // (a punch's PUNCH_FOR, or a back-off): the player is back at once even if
                // its own side has backed off or given up on us.
                let given_up = d.given_up.remove(a).is_some();
                match d.cands.get_mut(a) {
                    Some(c) => {
                        c.next_try = now;
                        c.fails = 0;
                    }
                    None if given_up => {
                        d.cands.insert(*a, disc::Cand::new(true, now));
                        d.note_cand_expiry(now);
                    }
                    None => {}
                }
            }
            drop(d);
            self.sh.log(&format!(
                "unblocked {norm}: punching its {} address(es) again now",
                addrs.len()
            ));
        }
        Ok(removed)
    }

    /// Ends the sessions of players on the block list (after it changed).
    pub fn kick_blocked(&self) {
        kick_blocked(&self.sh);
    }

    /// Deletes the router's port mapping (the game is exiting). Never blocks on a lock.
    pub fn release_port_map(&self) {
        self.sh.stop_mapping.store(true, Ordering::Relaxed);
        let mapping = self
            .sh
            .control
            .try_lock()
            .and_then(|mut c| c.mapping.take());
        if let Some(m) = mapping {
            m.remove();
        }
    }

    /// Says goodbye to every peer, drops the tunnels and stops the threads, waiting (a
    /// moment at most) for them to end: then dropping this `Inet` closes its sockets.
    pub fn stop(&self) {
        if self.sh.stop.swap(true, Ordering::Relaxed) {
            return;
        }
        self.sh.naps.stop();
        self.release_port_map();
        let now = Instant::now();
        let mut tx = TxBatch::default();
        let gone: Vec<Arc<SessionSlot>> =
            self.sh.sessions.write().drain().map(|(_, v)| v).collect();
        let mut bridges = Vec::new();
        {
            let mut cx = self.sh.cx_batched(&mut tx);
            for slot in &gone {
                let bridge = {
                    let mut v = slot.inner.lock();
                    v.removed = true;
                    if v.handshake.is_confirmed() {
                        v.send_close(&mut cx, now, true);
                    }
                    v.bridge.take_bridge()
                };
                slot.notify_all();
                if let Some(b) = bridge {
                    bridges.push(b);
                }
            }
        }
        self.sh.alt_sessions.write().clear();
        tx.flush(&self.sh.sock, self.sh.sock6.as_ref());
        for b in bridges {
            self.sh.host.tunnel_down(b.mesh, true);
            b.shut();
            self.sh.host.tunnel_closed(b.mesh);
        }
        {
            let d = self.sh.disc.lock();
            if let Some(x) = &d.dht {
                save_nodes(&self.sh.cfg.node_cache, &x.good_nodes());
            }
        }
        self.sh.wake_receivers();
        if self.sh.workers.wait_idle(STOP_WAIT) {
            for h in std::mem::take(&mut *self.sh.workers.handles.lock()) {
                let _ = h.join();
            }
        } else {
            self.sh
                .log("stopping: a thread is still busy; not waiting for it");
        }
    }
}

/// Atomically writes `bytes` to `path` via a unique sibling temp file and rename so concurrent
/// readers (such as other running copies polling the file) never observe a truncated file.
fn write_file_atomic(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("tmp");
    let pid = std::process::id();
    let mut attempt = 0u32;
    let (tmp_path, mut file) = loop {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".{file_name}.{pid}.{seq}.tmp"));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(f) => break (candidate, f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempt < 16 => {
                attempt += 1;
            }
            Err(e) => return Err(e),
        }
    };
    let write_res = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }
    Ok(())
}
