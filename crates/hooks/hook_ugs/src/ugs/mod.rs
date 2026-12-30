//! A local stand-in for Unity Gaming Services' multiplayer services: Authentication,
//! Lobby (with its Wire events) and Relay, for Unity games played on the LAN.
//!
//! The game's own UGS SDKs keep running. In a game started through PeerParty, lookups of the hosts below
//! resolve to this process's loopback address (127.80.x.y), where PeerParty's HTTPS
//! server (https/) answers. Requests whose `Host` is a Unity one come here
//! (`HTTPS`). The certificate is PeerParty's own, trusted inside the game only, two
//! ways (https/tls.rs): UnityTls
//! reads the Windows ROOT store and verifies the chain itself on MbedTLS
//! (discussions.unity.com/t/836095), so the ROOT store the game opens (crypt32's
//! `CertOpenStore`, hooked from crypt32's load for games that ship Lobby / Relay) comes
//! back with PeerParty's certificate listed too; and crypt32's `CertGetCertificateChain`
//! trusts that one certificate, for any path that asks Windows instead (UnityPlayer.dll
//! imports both). Nothing is written to any Windows store.
//!
//! - auth.rs: player-auth (anonymous, session-token and external-token sign-in; an
//!   unsigned JWT whose `sub` is the player id) and the player names API.
//! - lobby.rs: Lobby v1 on LAN lobbies (namespace `ugs.lobby`).
//! - wire.rs: Wire, the Centrifuge-over-WebSocket channel that carries lobby events.
//! - relay.rs: Relay allocations, and a Unity Relay protocol server in the host's copy.
//! - dtls.rs: DTLS 1.2 with a pre-shared key, for games that make the relay secure.
//! - data.rs: Cloud Save and Remote Config from disk (the real ones would refuse
//!   PeerParty's sign-in).
//!
//! References: Unity's REST API references (services.docs.unity.com/player-auth/v1,
//! /lobby/v1, /relay-allocations/v1); the public package sources of Unity Transport 2.x
//! (Runtime/Relay) for the Relay protocol; Centrifuge's client protocol
//! (github.com/centrifugal/protocol, MIT) for Wire's framing. No code was taken.
//!
//! On when the game ships Unity's Lobby, Relay or Multiplayer SDK
//! (its Managed folder or IL2CPP metadata names them), or with `PEERPARTY_UGS=1`.
//! `PEERPARTY_UGS=0` or `PEERPARTY_SKIP=ugs` turns it off. Games that only use
//! Authentication for other services (Remote Config, Cloud Save) are left alone, as
//! PeerParty's sign-in would make those services refuse the game.

pub mod auth;
pub mod data;
pub mod dtls;
pub mod lobby;
pub mod relay;
pub mod state;
pub mod wire;

pub use state::{UgsState, state};

use std::time::{Duration, Instant};

use peerparty_core::{Event, JoinResult, Lobby, PeerId};

use crate::https::server::Request;
use crate::log;
use crate::net::{self, Front};
use crate::util::json::Json;

/// The hosts PeerParty answers. Others (QoS, Analytics, Matchmaker, Vivox, Cloud Code,
/// Economy) are left alone.
pub const HOSTS: &[&str] = &[
    "player-auth.services.api.unity.com",
    "social.services.api.unity.com",
    "lobby.services.api.unity.com",
    "relay-allocations.services.api.unity.com",
    "wire.unity3d.com",
    "cloud-save.services.api.unity.com",
    "config.unity3d.com",
];

/// Whether a request's `Host` header is one of Unity's (port and case aside).
pub fn is_host(host: &str) -> bool {
    let h = crate::util::baas::normalize_host(host);
    HOSTS.contains(&h.as_str())
}

pub(crate) use crate::sys::lock_order::lock_sdk;

/// Parses a finite whole-number player or connection limit in `1..=100`.
pub(crate) fn parse_max_count(v: &Json) -> Option<u32> {
    let n = v.as_f64()?;
    if n.is_finite() && n.fract() == 0.0 && (1.0..=100.0).contains(&n) {
        Some(n as u32)
    } else {
        None
    }
}

/// Whether the stand-in is on for this game (see the module comment).
pub fn wanted() -> bool {
    net::enabled()
        && !net::skip("ugs")
        && match crate::config::HookConfig::global().sdk.ugs {
            Some(on) => on,
            None => ships_multiplayer(),
        }
        && !crate::modes::official("ugs")
}

/// Names whose presence says the game uses Lobby or Relay.
const MARKERS: &[&[u8]] = &[
    b"Unity.Services.Lobbies",
    b"Unity.Services.Relay",
    b"Unity.Services.Multiplayer",
];

/// Whether the game ships Unity's Lobby, Relay or Multiplayer SDK (checked once).
fn ships_multiplayer() -> bool {
    *state().found.get_or_init(|| {
        let Ok(exe) = std::env::current_exe() else { return false };
        let (Some(dir), Some(stem)) = (exe.parent(), exe.file_stem()) else { return false };
        let data = dir.join(format!("{}_Data", stem.to_string_lossy()));
        let managed = data.join("Managed");
        for dll in ["Unity.Services.Lobbies.dll", "Unity.Services.Relay.dll", "Unity.Services.Multiplayer.dll"] {
            if managed.join(dll).is_file() {
                log!("ugs: the game ships {dll}: Unity's Lobby and Relay come to peerparty");
                return true;
            }
        }
        let meta = data.join("il2cpp_data").join("Metadata").join("global-metadata.dat");
        if let Some(m) = scan_file_for_markers(&meta, MARKERS) {
            log!(
                "ugs: the game's IL2CPP metadata names {}: Unity's Lobby and Relay come to peerparty",
                String::from_utf8_lossy(m)
            );
            return true;
        }
        false
    })
}

fn scan_file_for_markers<'a>(path: &std::path::Path, markers: &'a [&'a [u8]]) -> Option<&'a [u8]> {
    use std::io::Read;
    const CHUNK: usize = 64 * 1024;
    let overlap = markers
        .iter()
        .map(|m| m.len())
        .max()
        .unwrap_or(0)
        .saturating_sub(1);
    let mut file = std::fs::File::open(path).ok()?;
    let mut buf = vec![0u8; overlap + CHUNK];
    let mut carry = 0usize;
    loop {
        let n = file.read(buf.get_mut(carry..)?).ok()?;
        if n == 0 {
            return None;
        }
        let end = carry + n;
        let window = buf.get(..end)?;
        if let Some(m) = markers.iter().copied().find(|m| contains(window, m)) {
            return Some(m);
        }
        let keep = overlap.min(end);
        buf.copy_within(end - keep..end, 0);
        carry = keep;
    }
}

pub(crate) fn contains(hay: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && hay.windows(needle.len()).any(|w| w == needle)
}

/// The address a lookup of `host` resolves to instead, or None to leave it alone.
pub fn redirect(host: &str) -> Option<String> {
    let trimmed = host.trim_end_matches('.');
    if !HOSTS.iter().any(|h| h.eq_ignore_ascii_case(trimmed)) || !wanted() {
        return None;
    }
    let h = if trimmed.bytes().any(|b| b.is_ascii_uppercase()) {
        std::borrow::Cow::Owned(trimmed.to_ascii_lowercase())
    } else {
        std::borrow::Cow::Borrowed(trimmed)
    };
    let ip = crate::https::server()?;
    start_pump();
    crate::log::throttled_key(("ugs redirect", h.as_ref()), 2, |n| {
        log!("ugs {h} -> {ip} (PeerParty's Unity Gaming Services) n={n}");
    });
    Some(ip.to_string())
}

/// Answers one request to a Unity host: (HTTP status, JSON body; empty for 204).
pub fn handle(req: &Request) -> (u16, String) {
    let host = crate::util::baas::normalize_host(req.header("Host").unwrap_or_default());
    let path = req.path.split('?').next().unwrap_or_default();
    crate::log::throttled_key(("ugs", &req.method, &host, path), 3, |n| {
        log!("ugs {} {host}{path} n={n}", req.method);
    });
    if net::lan().is_none() {
        return (
            503,
            error_body(
                503,
                0,
                "Service Unavailable",
                "PeerParty's LAN isn't running",
            ),
        );
    }
    start_pump();
    let body = Json::parse(&String::from_utf8_lossy(&req.body)).unwrap_or(Json::Null);
    match host.as_str() {
        "player-auth.services.api.unity.com" => auth::handle(&req.method, path, &body),
        "social.services.api.unity.com" => auth::names(&req.method, path, &body),
        "lobby.services.api.unity.com" => lobby::handle(&req.method, path, &body),
        "relay-allocations.services.api.unity.com" => relay::handle(&req.method, path, &body),
        "cloud-save.services.api.unity.com" => data::cloud_save(&req.method, &req.path, &body),
        "config.unity3d.com" => data::remote_config(&req.method, &req.path),
        _ => {
            crate::log::gap(
                "ugs",
                &format!("{} {host}{path} (not a peerparty service, 404)", req.method),
            );
            (
                404,
                error_body(404, 0, "Not Found", "not a peerparty service"),
            )
        }
    }
}

/// Unity's error body (Lobby's ErrorStatus, Relay's ErrorResponseBody, Auth's
/// AuthenticationErrorResponse share these fields).
pub fn error_body(status: u16, code: u32, title: &str, detail: &str) -> String {
    Json::obj(vec![
        (
            "type",
            Json::str("https://services.docs.unity.com/docs/errors"),
        ),
        ("status", Json::Num(status as f64)),
        ("title", Json::str(title)),
        ("detail", Json::str(detail)),
        ("code", Json::Num(code as f64)),
        ("details", Json::Arr(vec![])),
    ])
    .to_string()
}

// ---- identities ----

fn decode_player_id(player: &str) -> Option<[u8; 14]> {
    if player.len() != 28 {
        return None;
    }
    crate::util::encoding::unhex(player)?.try_into().ok()
}

fn find_peer_of(player: &str, peers: impl IntoIterator<Item = PeerId>) -> Option<PeerId> {
    let target = decode_player_id(player)?;
    peers.into_iter().find(|p| p.0[..14] == target)
}

/// A peer's UGS player id: 28 characters, like Unity's (lowercase hex here).
pub fn player_id(peer: PeerId) -> String {
    crate::util::encoding::hex(&peer.0[..14])
}

/// Returns the local player's 28-character UGS player id (empty if LAN is stopped).
pub fn my_player_id() -> String {
    net::lan().map(|l| player_id(l.me())).unwrap_or_default()
}

/// The LAN peer (us included) whose player id this is.
pub fn peer_of(player: &str) -> Option<PeerId> {
    let lan = net::lan()?;
    find_peer_of(
        player,
        std::iter::once(lan.me()).chain(lan.peers().into_iter().map(|(p, _)| p)),
    )
}

// ---- the LAN's events ----

/// Maximum number of completed searches or joins retained in `Waits`.
const MAX_WAITS: usize = 64;

/// Results of LAN searches and joins, handed from the pump to the waiting request.
#[derive(Default)]
pub(crate) struct Waits {
    searches: std::collections::HashMap<u64, Vec<Lobby>>,
    search_order: std::collections::VecDeque<u64>,
    joins: std::collections::HashMap<String, JoinResult>,
    join_order: std::collections::VecDeque<String>,
}

impl Waits {
    fn record_search(&mut self, search: u64, results: Vec<Lobby>) {
        crate::util::baas::bounded_fifo_insert(
            &mut self.searches,
            &mut self.search_order,
            search,
            results,
            MAX_WAITS,
            true,
        );
    }

    fn take_search(&mut self, search: u64) -> Option<Vec<Lobby>> {
        let val = self.searches.remove(&search)?;
        self.search_order.retain(|k| *k != search);
        Some(val)
    }

    fn record_join(&mut self, lobby: String, result: JoinResult) {
        crate::util::baas::bounded_fifo_insert(
            &mut self.joins,
            &mut self.join_order,
            lobby,
            result,
            MAX_WAITS,
            true,
        );
    }

    fn take_join(&mut self, lobby: &str) -> Option<JoinResult> {
        let val = self.joins.remove(lobby)?;
        self.join_order.retain(|k| k != lobby);
        Some(val)
    }
}

/// Starts (once) the thread that drains the LAN's events for UGS: search and join
/// results go to the waiting requests, lobby changes to lobby.rs (Wire events).
pub fn start_pump() {
    state().pump_started.get_or_init(|| {
        net::subscribe(Front::Ugs);
        std::thread::spawn(|| {
            loop {
                let events = net::take(Front::Ugs);
                let mut touched = Vec::new();
                for ev in events {
                    match ev {
                        Event::SearchDone { search, results } => {
                            let (m, cv) = &state().waits;
                            let mut w = m.lock();
                            w.record_search(search, results);
                            cv.notify_all();
                        }
                        Event::JoinDone { lobby, result } => {
                            let (m, cv) = &state().waits;
                            let mut w = m.lock();
                            w.record_join(lobby.clone(), result);
                            cv.notify_all();
                            touched.push(lobby);
                        }
                        Event::LobbyUpdated { lobby } | Event::MemberUpdated { lobby, .. } => {
                            touched.push(lobby);
                        }
                        Event::MemberStatus {
                            lobby: id,
                            member,
                            status,
                        } => {
                            lobby::member_status(&id, member, status);
                            touched.push(id);
                        }
                        Event::PeerLeft(_) => touched.extend(lobby::tracked()),
                        // A player asking this copy's relay for an allocation (relay.rs).
                        Event::ChanRequest { peer, socket } if socket == relay::SOCKET => {
                            if let Some(lan) = net::lan()
                                && lan.knows(peer)
                            {
                                lan.accept(peer, relay::SOCKET);
                            }
                        }
                        _ => {}
                    }
                }
                if let Some(lan) = net::lan() {
                    relay::serve(lan);
                }
                touched.sort();
                touched.dedup();
                for id in touched {
                    lobby::refresh(&id);
                }
                relay::tick();
                net::wait_events(Front::Ugs, Duration::from_millis(50));
            }
        });
    });
}

/// Runs a LAN search and waits for its results (at most `wait`).
pub fn search(query: peerparty_core::Query, wait: Duration) -> Vec<Lobby> {
    let Some(lan) = net::lan() else {
        return Vec::new();
    };
    start_pump();
    let id = lan.search(query);
    let (m, cv) = &state().waits;
    let deadline = Instant::now() + wait;
    let mut w = m.lock();
    loop {
        if let Some(r) = w.take_search(id) {
            return r;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            log!("ugs: LAN search timed out");
            return Vec::new();
        }
        w = w.wait_timeout(cv, left);
    }
}

/// Waits for a join the LAN engine is running to finish.
pub fn wait_join(lobby: &str, wait: Duration) -> JoinResult {
    let (m, cv) = &state().waits;
    let deadline = Instant::now() + wait;
    let mut w = m.lock();
    loop {
        if let Some(r) = w.take_join(lobby) {
            return r;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return JoinResult::TimedOut;
        }
        w = w.wait_timeout(cv, left);
    }
}

/// Forgets a stale join result before a new join (a retried join must not see it).
pub fn clear_join(lobby: &str) {
    crate::sys::lock(&state().waits.0).take_join(lobby);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn player_ids_are_28_characters_and_found_by_host_name() {
        let id = player_id(PeerId([0xab; 16]));
        assert_eq!(id.len(), 28);
        assert_eq!(id, "abababababababababababababab");
        assert!(is_host("Lobby.Services.Api.Unity.Com:443"));
        assert!(is_host("wire.unity3d.com"));
        assert!(!is_host("qos-discovery.services.api.unity.com"));
        assert!(!is_host("a3cac.playfabapi.com"));
    }

    #[test]
    fn player_id_lut_encodes_all_hex_nibbles() {
        let peer = PeerId([
            0x00, 0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc, 0xde, 0xf0, 0x0f, 0xaa, 0x55, 0x01, 0xfe,
            0x99, 0x88,
        ]);
        assert_eq!(player_id(peer), "00123456789abcdef00faa5501fe");
    }

    #[test]
    fn decode_player_id_validates_case_length_and_hex() {
        let expected = [
            0x00, 0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc, 0xde, 0xf0, 0x0f, 0xaa, 0x55, 0x01, 0xfe,
        ];
        assert_eq!(
            decode_player_id("00123456789AbCdEf00FaA5501FE"),
            Some(expected)
        );
        assert_eq!(
            decode_player_id("00123456789ABCDEF00FAA5501FE"),
            Some(expected)
        );
        assert_eq!(decode_player_id(""), None);
        assert_eq!(decode_player_id("00123456789abcdef00faa5501f"), None);
        assert_eq!(decode_player_id("00123456789abcdef00faa5501fe0"), None);
        assert_eq!(decode_player_id("00123456789abcdef00faa5501fe00"), None);
        assert_eq!(decode_player_id("00123456789abcdef00faa5501fg"), None);
        assert_eq!(decode_player_id("zz123456789abcdef00faa5501fe"), None);
        assert_eq!(decode_player_id("00123456789abcdef00faa5501f "), None);
        assert_eq!(decode_player_id("00123456789abcdef00faa5501é"), None);
    }

    #[test]
    fn find_peer_of_matches_mixed_case_and_ignores_trailing_bytes() {
        let p1 = PeerId([
            0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e,
            0xaa, 0xbb,
        ]);
        let p2 = PeerId([
            0x10, 0x20, 0x30, 0x40, 0x50, 0x60, 0x70, 0x80, 0x90, 0xa0, 0xb0, 0xc0, 0xd0, 0xe0,
            0xcc, 0xdd,
        ]);
        let p3 = PeerId([
            0xfe, 0xdc, 0xba, 0x98, 0x76, 0x54, 0x32, 0x10, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab,
            0xee, 0xff,
        ]);
        let peers = [p1, p2, p3];

        assert_eq!(find_peer_of(&player_id(p2), peers), Some(p2));
        assert_eq!(
            find_peer_of("FEdCbA98765432100123456789Ab", peers),
            Some(p3)
        );
        // Bytes 14..16 are not part of the UGS player id.
        assert_eq!(
            find_peer_of("0102030405060708090a0b0c0d0e", peers),
            Some(p1)
        );
        assert_eq!(find_peer_of("ffffffffffffffffffffffffffff", peers), None);
        assert_eq!(find_peer_of("not-hex", peers), None);
    }

    #[test]
    fn waits_evicts_oldest_not_arbitrary() {
        let mut w = Waits::default();
        for i in 0..MAX_WAITS as u64 {
            w.record_search(i, Vec::new());
            w.record_join(format!("l-{i}"), JoinResult::Ok);
        }
        // Refresh key 0 so key 1 becomes the oldest.
        w.record_search(0, Vec::new());
        w.record_join("l-0".into(), JoinResult::Ok);
        w.record_search(MAX_WAITS as u64, Vec::new());
        w.record_join(format!("l-{MAX_WAITS}"), JoinResult::Ok);

        assert_eq!(w.searches.len(), MAX_WAITS);
        assert!(w.searches.contains_key(&0));
        assert!(!w.searches.contains_key(&1));
        assert!(w.searches.contains_key(&(MAX_WAITS as u64)));

        assert_eq!(w.joins.len(), MAX_WAITS);
        assert!(w.joins.contains_key("l-0"));
        assert!(!w.joins.contains_key("l-1"));
        assert!(w.joins.contains_key(&format!("l-{MAX_WAITS}")));
    }
}
