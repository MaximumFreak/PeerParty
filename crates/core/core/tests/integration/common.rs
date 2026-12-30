//! Shared helpers for `core`'s integration test binary.

use std::time::Duration;

use peerparty_core::inet::{self, RoomCode};
use peerparty_core::*;

pub fn quiet(_: &str) {}

pub fn noisy(s: &str) {
    if std::env::var_os("PEERPARTY_TEST_LOG").is_some() {
        eprintln!("{s}");
    }
}

/// Claims a unique port block for one integration test module and returns `base + offset`.
#[macro_export]
macro_rules! define_base_port {
    ($fn_name:ident) => {
        fn $fn_name(offset: u16) -> u16 {
            // This module's own block of ports, claimed for this process from every other
            // test on this PC (crates/core/core/src/test_ports.rs).
            static BASE: std::sync::OnceLock<u16> = std::sync::OnceLock::new();
            assert!(
                offset < peerparty_core::test_ports::BLOCK,
                "port offset {offset} is past the block"
            );
            *BASE.get_or_init(|| {
                peerparty_core::test_ports::claim(peerparty_core::test_ports::BLOCK)
            }) + offset
        }
    };
}

pub fn room_cfg(room: &RoomCode, port: u16, peers: Vec<String>) -> inet::Config {
    let mut c = inet::Config::new(room.clone());
    c.port = port;
    c.peers = peers;
    c.dht = false;
    c.stun = Vec::new();
    c.node_cache = None;
    c
}

pub fn start_lan(game: &str, port: u16, name: &str, log: fn(&str)) -> Lan {
    crate::take_turn();
    Lan::start(Options {
        game: game.into(),
        identity: Identity::ephemeral(name),
        discovery_port: port,
        extra_targets: Vec::new(),
        log,
        internet: None,
        public: None,
        lan_discovery: true,
        public_voice: None,
    })
    .expect("start")
}

pub fn wait_event(
    lan: &Lan,
    seen: &mut Vec<Event>,
    secs: u64,
    want: impl Fn(&Event) -> bool,
    with_status: bool,
) -> Event {
    crate::wait_for(Duration::from_secs(secs), || {
        if let Some(i) = seen.iter().position(&want) {
            return Some(seen.remove(i));
        }
        lan.tick();
        seen.extend(lan.poll());
        None
    })
    .unwrap_or_else(|| {
        if with_status {
            panic!(
                "timed out; events so far: {seen:#?}; status {:#?}",
                lan.internet_status()
            )
        }
        panic!("timed out; events so far: {seen:#?}")
    })
}

pub fn public_cfg(
    name: &str,
    port: u16,
    node: Option<std::net::SocketAddr>,
    peers: Vec<String>,
) -> inet::Config {
    let mut c = inet::Config::public(inet::public::PublicCfg::ephemeral(name));
    c.port = port;
    c.peers = peers;
    c.dht = node.is_some();
    c.bootstrap = node.map(|n| vec![n.to_string()]).unwrap_or_default();
    c.stun = Vec::new();
    c.node_cache = None;
    c.allow_private = true;
    c
}

/// Opens channel "game" from `b` to `a` and verifies the initial `"hello"` arrives.
pub fn open_channel(
    a: &Lan,
    ea: &mut Vec<Event>,
    b: &Lan,
    eb: &mut Vec<Event>,
    secs: u64,
) -> PeerId {
    assert_eq!(
        b.send(
            a.me(),
            "game",
            1,
            b"hello",
            peerparty_core::SendOpts::RELIABLE,
        ),
        SendResult::Held
    );
    wait_event(
        a,
        ea,
        secs,
        |e| {
            *e == Event::ChanRequest {
                peer: b.me(),
                socket: "game".into(),
            }
        },
        false,
    );
    a.accept(b.me(), "game");
    wait_event(a, ea, secs, |e| matches!(e, Event::ChanOpen { .. }), false);
    wait_event(b, eb, secs, |e| matches!(e, Event::ChanOpen { .. }), false);
    let p = crate::wait_for(Duration::from_secs(secs), || {
        a.tick();
        a.receive(Some(1))
    })
    .unwrap_or_else(|| panic!("no hello on channel 1"));
    assert_eq!(p.data, b"hello");
    p.peer
}
