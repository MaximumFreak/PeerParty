//! Public sessions: several copies on one PC, each in public mode with its own key, meet
//! through a loopback DHT node and see each other's lobbies, with no address anywhere a
//! game or the UI would show it; forged handshakes and blocked players get nowhere.

use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use peerparty_core::inet::{self, RoomCode, crypto, public, redact};
use peerparty_core::*;

/// What the engines of the tests that don't read their log say.
static LOGS: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn record(to: &Mutex<Vec<String>>, s: &str) {
    if std::env::var_os("PEERPARTY_TEST_LOG").is_some() {
        eprintln!("{s}");
    }
    let mut l = to.lock().unwrap();
    if l.len() < 200_000 {
        l.push(s.to_string());
    }
}

fn log(s: &str) {
    record(&LOGS, s);
}

std::thread_local! {
    /// Where engines this thread starts log (`own_log!`).
    static LOG_HERE: std::cell::Cell<fn(&str)> = const { std::cell::Cell::new(log) };
}

/// The log function for an engine started on this thread now.
fn test_log() -> fn(&str) {
    LOG_HERE.with(|l| l.get())
}

/// A log of this test's own: the engines it starts after this (on its thread) log only
/// there, so what it looks for, or makes sure isn't there, is never another test's
/// line. The tests run side by side in one process.
macro_rules! own_log {
    () => {{
        static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());
        fn to_own(s: &str) {
            record(&LINES, s);
        }
        LOG_HERE.with(|l| l.set(to_own));
        &LINES
    }};
}

mod access;
mod discovery;
mod forwarding;
mod handshake;
mod lobbies;

fn base_port(offset: u16) -> u16 {
    // This file's own block of ports, claimed for this process from every other test
    // on this PC (core/src/test_ports.rs).
    static BASE: std::sync::OnceLock<u16> = std::sync::OnceLock::new();
    assert!(
        offset < peerparty_core::test_ports::BLOCK,
        "port offset {offset} is past the block"
    );
    *BASE.get_or_init(|| peerparty_core::test_ports::claim(peerparty_core::test_ports::BLOCK))
        + offset
}

struct Node {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    t: Option<std::thread::JoinHandle<()>>,
}

impl Node {
    fn start() -> Node {
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        sock.set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        let addr = sock.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let s2 = stop.clone();
        let t = std::thread::spawn(move || {
            let mut n = inet::dht::TestNode::default();
            let mut buf = [0u8; 2048];
            while !s2.load(Ordering::Relaxed) {
                if let Ok((len, from)) = sock.recv_from(&mut buf)
                    && let Some(r) = n.answer(from, &buf[..len])
                {
                    let _ = sock.send_to(&r, from);
                }
            }
        });
        Node {
            addr,
            stop,
            t: Some(t),
        }
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.t.take() {
            let _ = t.join();
        }
    }
}

fn public_cfg(name: &str, port: u16, node: Option<SocketAddr>, peers: Vec<String>) -> inet::Config {
    let mut c = inet::Config::public(public::PublicCfg::ephemeral(name));
    c.port = port;
    c.peers = peers;
    c.dht = node.is_some();
    c.bootstrap = node.map(|n| vec![n.to_string()]).unwrap_or_default();
    c.stun = Vec::new();
    c.node_cache = None;
    c.allow_private = true;
    // Ann and Ben announce to the test node together: look again in a second, not 15.
    c.early_lookup_every = Duration::from_secs(1);
    c
}

fn start(game: &str, lan_name: &str, disc: u16, public: inet::Config) -> Lan {
    crate::take_turn();
    Lan::start(Options {
        game: game.into(),
        identity: Identity::ephemeral(lan_name),
        discovery_port: disc,
        extra_targets: Vec::new(),
        log: test_log(),
        internet: None,
        public: Some(public),
        lan_discovery: false,
        public_voice: None,
    })
    .expect("start")
}

fn pump(lans: &[&Lan], seen: &mut [Vec<Event>]) {
    for (l, s) in lans.iter().zip(seen.iter_mut()) {
        l.tick();
        s.extend(l.poll());
    }
}

fn wait_all(
    lans: &[&Lan],
    seen: &mut [Vec<Event>],
    secs: u64,
    done: impl Fn(&[Vec<Event>]) -> bool,
) {
    assert!(
        super::wait_until(Duration::from_secs(secs), || {
            if done(seen) {
                return true;
            }
            pump(lans, seen);
            false
        }),
        "timed out; events {seen:#?}; status {:#?}",
        lans.iter().map(|l| l.public_status()).collect::<Vec<_>>()
    );
}

fn joined(seen: &[Event], who: PeerId) -> bool {
    seen.contains(&Event::PeerJoined(who))
}

fn is_stand_in(ip: std::net::IpAddr) -> bool {
    matches!(ip, std::net::IpAddr::V4(v) if v.octets()[0] == 198 && (v.octets()[1] & 0xfe) == 18)
}

/// A raw test player (no mesh behind it): handshakes with `a` at `target` from a fresh
/// socket with `key`, and says whether `a` lists it as connected within `secs`.
struct Raw {
    /// The peer id it says it is.
    id: PeerId,
    sock: UdpSocket,
    eph: crypto::Ephemeral,
    theirs: [u8; 48],
    connected: bool,
}

fn raw_connect(
    a: &Lan,
    target: SocketAddr,
    game: &str,
    key: &public::IdentityKey,
    name: &str,
    secs: u64,
) -> Raw {
    raw_connect_as(
        a,
        target,
        game,
        key,
        PeerId::of_key(&key.public()),
        name,
        secs,
    )
}

/// `raw_connect` with a given peer id (the same player started again).
fn raw_connect_as(
    a: &Lan,
    target: SocketAddr,
    game: &str,
    key: &public::IdentityKey,
    id: PeerId,
    name: &str,
    secs: u64,
) -> Raw {
    let room = RoomCode::public();
    let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    sock.set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let eph = crypto::Ephemeral::new();
    let mut buf = [0u8; 2048];
    let deadline = Instant::now() + Duration::from_secs(secs);
    let mut init = inet::testing::init(&room, &eph);
    let theirs = loop {
        sock.send_to(&init, target).unwrap();
        a.tick();
        a.poll();
        if let Ok((n, _)) = sock.recv_from(&mut buf) {
            if let Some(b) = inet::testing::confirm_sender(&room, &eph, &buf[..n]) {
                break b;
            }
            if let Some(again) = inet::testing::init_answering(&room, &eph, &buf[..n]) {
                init = again;
            }
        }
        if Instant::now() >= deadline {
            return Raw {
                id,
                sock,
                eph,
                theirs: [0; 48],
                connected: false,
            };
        }
    };
    let info = inet::testing::peer_info(id, game, name);
    let body = public::advert(
        key,
        &RoomCode::public().room_id(),
        &eph.blob,
        &theirs,
        &info,
    );
    sock.send_to(
        &inet::testing::confirm(&room, &eph, &theirs, &body).unwrap(),
        target,
    )
    .unwrap();
    let fp = public::fingerprint(&key.public());
    let connected = super::wait_until(deadline.saturating_duration_since(Instant::now()), || {
        a.tick();
        a.poll();
        a.public_status()
            .unwrap()
            .peers
            .iter()
            .any(|p| p.connected && p.key.as_deref() == Some(&fp))
    });
    Raw {
        id,
        sock,
        eph,
        theirs,
        connected,
    }
}

/// Pumps every copy, accepting any channel asked for, until a packet on `socket`
/// reaches `to`; its data.
fn arrives(lans: &[&Lan], to: usize, socket: &str, secs: u64) -> Option<Vec<u8>> {
    super::wait_for(Duration::from_secs(secs), || {
        for l in lans {
            l.tick();
            for e in l.poll() {
                if let Event::ChanRequest { peer, socket } = e {
                    l.accept(peer, &socket);
                }
            }
        }
        lans[to]
            .receive_where(None, |s| s == socket)
            .map(|p| p.data)
    })
}

fn search(lans: &[&Lan], seen: &mut [Vec<Event>], who: usize, q: Query) -> Vec<Lobby> {
    let id = lans[who].search(q);
    super::wait_for(Duration::from_secs(15), || {
        pump(lans, seen);
        seen[who].iter().find_map(|e| match e {
            Event::SearchDone { search: s, results } if *s == id => Some(results.clone()),
            _ => None,
        })
    })
    .expect("no search result")
}

fn join_result(
    lans: &[&Lan],
    seen: &mut [Vec<Event>],
    who: usize,
    lobby: &str,
    secs: u64,
) -> JoinResult {
    let from = seen[who].len();
    super::wait_for(Duration::from_secs(secs), || {
        pump(lans, seen);
        seen[who][from..].iter().find_map(|e| match e {
            Event::JoinDone { lobby: l, result } if l == lobby => Some(*result),
            _ => None,
        })
    })
    .expect("the join never finished")
}

/// The results of joins to `lobbies` sent at once, in that order: what `who` heard since
/// event `from`.
fn join_results(
    lans: &[&Lan],
    seen: &mut [Vec<Event>],
    who: usize,
    from: usize,
    lobbies: &[&Lobby],
    secs: u64,
) -> Vec<JoinResult> {
    super::wait_for(Duration::from_secs(secs), || {
        pump(lans, seen);
        let done: Vec<Option<JoinResult>> = lobbies
            .iter()
            .map(|l| {
                seen[who][from..].iter().find_map(|e| match e {
                    Event::JoinDone { lobby, result, .. } if *lobby == l.id => Some(*result),
                    _ => None,
                })
            })
            .collect();
        done.iter()
            .all(Option::is_some)
            .then(|| done.into_iter().flatten().collect())
    })
    .expect("a join never finished")
}
