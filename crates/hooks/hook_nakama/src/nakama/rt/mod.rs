//! Nakama Realtime WebSocket server (`/ws`) and LAN event/packet pump.
//!
//! Speaks Nakama's JSON `Envelope` protocol (protojson `UseProtoNames: true`) over RFC 6455
//! WebSockets on TLS (`serve_tls`) or cleartext TCP (`serve_plain`), backed by PeerParty's
//! LAN lobbies (`nakama.match`, `nakama.party`, `nakama.mm`) and P2P channels
//! (`nakama:match`, `nakama:party`, `nakama:chat`).

use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Lobby, Permission, Query};

use crate::https::Request;
use crate::net::Front;
use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::encoding::uuid;
use crate::util::json::Json;
use crate::util::ws::{
    OP_BINARY, OP_CLOSE, OP_PING, OP_PONG, OP_TEXT, accept_key, frame, parse_frame,
};

use super::auth::local_identity;
use super::{
    CHAT_SOCK, MATCH_NS, MATCH_SOCK, MM_NS, PARTY_NS, PARTY_SOCK, peer_from_uuid, peer_uuid,
};

/// WebSocket read poll interval so outbound pushes are delivered promptly.
pub const POLL: Duration = Duration::from_millis(25);
/// Pump thread poll interval for LAN events and incoming P2P packets.
const PUMP_POLL: Duration = Duration::from_millis(20);
/// Maximum assembled WebSocket message size (1 MiB); larger closes with 1009.
const MESSAGE_MAX: usize = 1 << 20;
/// Maximum payload bytes for a single match/party/chat packet relayed over LAN.
const MAX_RELAY_PAYLOAD: usize = 64 * 1024;
/// Maximum tracked subscriptions/tickets per socket.
const MAX_PER_SOCKET: usize = 64;
/// Maximum pending LAN search or join records retained simultaneously.
const MAX_PENDING_SEARCHES: usize = 256;
const MAX_PENDING_JOINS: usize = 256;
/// Interval between matchmaking lobby discovery polls while tickets are active.
const MM_POLL_INTERVAL: Duration = Duration::from_millis(500);
/// Grace period before leaving a matched `MM_NS` lobby so peers polling shortly after still converge.
const MM_LEAVE_GRACE: Duration = Duration::from_millis(1500);

enum Out {
    Text(String),
}

#[derive(Clone, Copy)]
enum JoinKind {
    Match { create_on_not_found: bool },
    Party,
}

struct PendingJoin {
    conn_id: u64,
    cid: Option<String>,
    session_id: String,
    kind: JoinKind,
}

struct MatchmakerTicket {
    ticket: String,
    lobby_id: String,
    min_count: usize,
    max_count: usize,
    query: String,
}

struct SocketEntry {
    tx: Sender<Out>,
    matches: HashSet<String>,
    parties: HashSet<String>,
    channels: HashSet<String>,
    following_status: HashSet<String>,
    follow_all_status: bool,
    tickets: Vec<MatchmakerTicket>,
}

struct RtState {
    next_conn: AtomicU64,
    sockets: Mutex<HashMap<u64, SocketEntry>>,
    /// Cached latest search results for REST `GET /v2/match` and `GET /v2/party`.
    known_matches: Mutex<Vec<Lobby>>,
    known_parties: Mutex<Vec<Lobby>>,
    /// Maps pending `lan.search(...)` ids to their namespace.
    pending_searches: Mutex<HashMap<u64, &'static str>>,
    /// Pending async `lan.join_by_id` requests awaiting `Event::JoinDone`.
    pending_joins: Mutex<HashMap<String, Vec<PendingJoin>>>,
    /// Matched `MM_NS` lobbies scheduled to be left after `MM_LEAVE_GRACE`.
    delayed_leaves: Mutex<Vec<(Instant, String)>>,
}

impl RtState {
    fn new() -> Self {
        Self {
            next_conn: AtomicU64::new(1),
            sockets: Mutex::new("nakama.rt.sockets", HashMap::new()),
            known_matches: Mutex::new("nakama.rt.matches", Vec::new()),
            known_parties: Mutex::new("nakama.rt.parties", Vec::new()),
            pending_searches: Mutex::new("nakama.rt.searches", HashMap::new()),
            pending_joins: Mutex::new("nakama.rt.joins", HashMap::new()),
            delayed_leaves: Mutex::new("nakama.rt.delayed_leaves", Vec::new()),
        }
    }
}

fn register_search(sid: u64, ns: &'static str) {
    let mut searches = lock_ordered(
        &state().pending_searches,
        LockLevel::SdkState,
        "nakama.rt.searches",
    );
    if searches.len() >= MAX_PENDING_SEARCHES
        && let Some(oldest) = searches.keys().copied().min()
    {
        searches.remove(&oldest);
    }
    searches.insert(sid, ns);
}

fn state() -> &'static RtState {
    static STATE: OnceLock<RtState> = OnceLock::new();
    STATE.get_or_init(RtState::new)
}

/// Starts the background LAN event and P2P packet pump thread once.
pub fn ensure_pump() {
    static PUMP: OnceLock<()> = OnceLock::new();
    PUMP.get_or_init(|| {
        crate::net::subscribe(Front::Nakama);
        let res = std::thread::Builder::new()
            .name("peerparty-nakama-pump".into())
            .spawn(pump_loop);
        if let Err(e) = res {
            crate::log!("nakama: could not start event pump: {e}");
        }
    });
}

fn pump_loop() {
    let mut last_mm_poll = Instant::now();
    loop {
        if let Some(lan) = crate::net::lan_if_started() {
            for ev in crate::net::take(Front::Nakama) {
                handle_lan_event(lan, ev);
            }
            while let Some(pkt) = lan.receive_where(None, |s| {
                s == MATCH_SOCK || s == PARTY_SOCK || s == CHAT_SOCK
            }) {
                handle_lan_packet(lan, pkt.peer, &pkt.socket, &pkt.data);
            }
            let due_leaves: Vec<String> = {
                let now = Instant::now();
                let mut dl = lock_ordered(
                    &state().delayed_leaves,
                    LockLevel::SdkState,
                    "nakama.rt.delayed_leaves",
                );
                let mut due = Vec::new();
                dl.retain(|(when, lid)| {
                    if *when <= now {
                        due.push(lid.clone());
                        false
                    } else {
                        true
                    }
                });
                due
            };
            for lid in due_leaves {
                let _ = lan.leave(&lid);
            }
            if last_mm_poll.elapsed() >= MM_POLL_INTERVAL {
                let has_tickets =
                    lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets")
                        .values()
                        .any(|s| !s.tickets.is_empty());
                if has_tickets {
                    let mm_in_flight = lock_ordered(
                        &state().pending_searches,
                        LockLevel::SdkState,
                        "nakama.rt.searches",
                    )
                    .values()
                    .any(|&ns| ns == MM_NS);
                    if !mm_in_flight {
                        let sid = lan.search(Query::new(MM_NS));
                        register_search(sid, MM_NS);
                    }
                }
                last_mm_poll = Instant::now();
            }
        }
        crate::net::wait_events(Front::Nakama, PUMP_POLL);
    }
}

/// REST `GET /v2/match` — returns active LAN matches (plus triggers a fresh LAN search).
pub fn list_matches_rest() -> (u16, String) {
    ensure_pump();
    let Some(lan) = crate::net::lan() else {
        return (200, r#"{"matches":[]}"#.to_string());
    };
    let sid = lan.search(Query::new(MATCH_NS));
    register_search(sid, MATCH_NS);

    let mut seen = HashSet::new();
    let mut matches = Vec::new();
    let my_lobbies = lan.my_lobbies(MATCH_NS);
    let cached = lock_ordered(
        &state().known_matches,
        LockLevel::SdkState,
        "nakama.rt.matches",
    )
    .clone();
    for lobby in my_lobbies.into_iter().chain(cached) {
        if !seen.insert(lobby.id.clone()) {
            continue;
        }
        let label = lobby_attr_str(&lobby, "label").unwrap_or("");
        matches.push(Json::obj(vec![
            ("match_id", Json::str(&lobby.id)),
            ("authoritative", Json::Bool(false)),
            ("label", Json::str(label)),
            ("size", Json::int(lobby.members.len() as i64)),
            ("tick_rate", Json::int(0)),
            ("handler_name", Json::str("")),
        ]));
    }
    (
        200,
        Json::obj(vec![("matches", Json::Arr(matches))]).to_string(),
    )
}

/// REST `GET /v2/party` — returns active LAN parties (plus triggers a fresh LAN search).
pub fn list_parties_rest() -> (u16, String) {
    ensure_pump();
    let Some(lan) = crate::net::lan() else {
        return (200, r#"{"parties":[]}"#.to_string());
    };
    let sid = lan.search(Query::new(PARTY_NS));
    register_search(sid, PARTY_NS);

    let mut seen = HashSet::new();
    let mut parties = Vec::new();
    let my_lobbies = lan.my_lobbies(PARTY_NS);
    let cached = lock_ordered(
        &state().known_parties,
        LockLevel::SdkState,
        "nakama.rt.parties",
    )
    .clone();
    for lobby in my_lobbies.into_iter().chain(cached) {
        if !seen.insert(lobby.id.clone()) {
            continue;
        }
        let label = lobby_attr_str(&lobby, "label").unwrap_or("");
        parties.push(Json::obj(vec![
            ("party_id", Json::str(&lobby.id)),
            ("open", Json::Bool(lobby.permission == Permission::Public)),
            ("max_size", Json::int(i64::from(lobby.max_members))),
            ("label", Json::str(label)),
        ]));
    }
    (
        200,
        Json::obj(vec![("parties", Json::Arr(parties))]).to_string(),
    )
}

/// WebSocket upgrade handler on plain TCP (`ws://.../ws`).
pub fn serve_plain(conn: TcpStream, req: &Request, pending: Vec<u8>) {
    let _ = conn.set_read_timeout(Some(POLL));
    serve_stream(conn, req, pending);
}

fn too_big(message: usize, pending: usize) -> bool {
    message > MESSAGE_MAX || pending > MESSAGE_MAX + 14
}

fn append_frame(message: &mut Vec<u8>, payload: &[u8]) -> bool {
    if message.len().saturating_add(payload.len()) > MESSAGE_MAX {
        return false;
    }
    message.extend_from_slice(payload);
    true
}

/// Runs a Nakama real-time WebSocket session on an upgraded stream until it closes.
pub fn serve_stream<S: Read + Write>(mut stream: S, req: &Request, mut pending: Vec<u8>) {
    ensure_pump();
    let Some(key) = req.header("Sec-WebSocket-Key").map(str::to_string) else {
        let _ = stream.write_all(
            b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
        return;
    };
    let head = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
        accept_key(&key)
    );
    if stream.write_all(head.as_bytes()).is_err() {
        return;
    }
    let conn_id = state().next_conn.fetch_add(1, Ordering::Relaxed);
    let session_id = uuid();
    let (tx, rx): (Sender<Out>, Receiver<Out>) = mpsc::channel();
    {
        let mut sockets = lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
        sockets.insert(
            conn_id,
            SocketEntry {
                tx,
                matches: HashSet::new(),
                parties: HashSet::new(),
                channels: HashSet::new(),
                following_status: HashSet::new(),
                follow_all_status: false,
                tickets: Vec::new(),
            },
        );
    }
    let (uid, _) = local_identity();
    crate::log!("nakama rt: socket {conn_id} open (user={uid})");

    let mut message: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 16384];
    let result: io::Result<()> = (|| loop {
        loop {
            match rx.try_recv() {
                Ok(Out::Text(t)) => stream.write_all(&frame(OP_TEXT, t.as_bytes()))?,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Ok(()),
            }
        }
        while let Some((fin, opcode, payload, used)) = parse_frame(&pending) {
            pending.drain(..used);
            match opcode {
                0 | OP_TEXT | OP_BINARY => {
                    if !append_frame(&mut message, &payload) {
                        let _ = stream.write_all(&frame(OP_CLOSE, &1009u16.to_be_bytes()));
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "nakama ws message exceeds limit",
                        ));
                    }
                    if fin {
                        let text = String::from_utf8_lossy(&message).to_string();
                        message.clear();
                        if let Some(reply) = handle_envelope(conn_id, &session_id, &text) {
                            stream.write_all(&frame(OP_TEXT, reply.as_bytes()))?;
                        }
                    }
                }
                OP_CLOSE => {
                    let _ = stream.write_all(&frame(OP_CLOSE, &payload[..payload.len().min(2)]));
                    return Ok(());
                }
                OP_PING => stream.write_all(&frame(OP_PONG, &payload))?,
                _ => {}
            }
        }
        if too_big(message.len(), pending.len()) {
            let _ = stream.write_all(&frame(OP_CLOSE, &1009u16.to_be_bytes()));
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "nakama ws frame exceeds limit",
            ));
        }
        match stream.read(&mut chunk) {
            Ok(0) => return Ok(()),
            Ok(n) => pending.extend_from_slice(&chunk[..n]),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(e) => return Err(e),
        }
    })();

    {
        let mut joins = lock_ordered(
            &state().pending_joins,
            LockLevel::SdkState,
            "nakama.rt.joins",
        );
        joins.retain(|_, waiters| {
            waiters.retain(|w| w.conn_id != conn_id);
            !waiters.is_empty()
        });
    }
    let removed =
        lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets").remove(&conn_id);
    if let Some(entry) = removed
        && let Some(lan) = crate::net::lan_if_started()
    {
        for m in entry.matches {
            let _ = lan.leave(&m);
        }
        for p in entry.parties {
            let _ = lan.leave(&p);
        }
        for t in entry.tickets {
            let _ = lan.leave(&t.lobby_id);
        }
    }
    match result {
        Ok(()) => crate::log!("nakama rt: socket {conn_id} closed"),
        Err(e) => crate::log!("nakama rt: socket {conn_id} ended: {e}"),
    }
}

mod handlers;
mod lan_sync;
pub(crate) use handlers::handle_envelope;
use lan_sync::{handle_lan_event, handle_lan_packet, lobby_attr_str};

#[cfg(test)]
mod tests;
