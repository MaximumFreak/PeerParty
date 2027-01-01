//! Nakama Realtime WebSocket server (`/ws`) and LAN event/packet pump.
//!
//! Speaks Nakama's JSON `Envelope` protocol (protojson `UseProtoNames: true`) over RFC 6455
//! WebSockets on TLS (`serve_tls`) or cleartext TCP (`serve_plain`), backed by PeerParty's
//! LAN lobbies (`nakama.match`, `nakama.party`, `nakama.mm`) and P2P channels
//! (`nakama:match`, `nakama:party`, `nakama:chat`).

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::time::{Duration, Instant};

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Attr, Lobby, Member, PeerId, Permission, Query, Value};

use crate::https::Request;
use crate::net::Front;
use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::encoding::uuid;
use crate::util::json::Json;
use crate::util::ws::{FrameAction, handshake_response, serve_frames, write_text_frame};

use super::auth::local_identity;
use super::{
    CHAT_SOCK, MATCH_NS, MATCH_SOCK, MM_NS, PARTY_NS, PARTY_SOCK, peer_from_uuid, peer_uuid,
};

/// WebSocket read poll interval so outbound pushes are delivered promptly.
pub const POLL: Duration = Duration::from_millis(25);
/// Pump thread poll interval for LAN events and incoming P2P packets.
const PUMP_POLL: Duration = Duration::from_millis(20);
const PUMP_BATCH: usize = 64;
/// Maximum assembled WebSocket message size (1 MiB); larger closes with 1009.
const MESSAGE_MAX: usize = 1 << 20;
/// Maximum payload bytes for a single match/party/chat packet relayed over LAN.
const MAX_RELAY_PAYLOAD: usize = 64 * 1024;
/// Maximum tracked subscriptions/tickets per socket.
const MAX_PER_SOCKET: usize = 64;
/// Maximum concurrent WebSocket sessions tracked by the realtime server.
const MAX_SOCKETS: usize = 32;
/// Maximum pending delayed matchmaking lobby leaves retained simultaneously.
const MAX_DELAYED_LEAVES: usize = 256;
/// Maximum pending LAN search or join records retained simultaneously.
const MAX_PENDING_SEARCHES: usize = 256;
const MAX_PENDING_JOINS: usize = 256;
/// Maximum pending join waiters queued per lobby ID.
const MAX_WAITERS_PER_LOBBY: usize = 16;
/// Interval between matchmaking lobby discovery polls while tickets are active.
const MM_POLL_INTERVAL: Duration = Duration::from_millis(500);
/// Grace period before leaving a matched `MM_NS` lobby so peers polling shortly after still converge.
const MM_LEAVE_GRACE: Duration = Duration::from_millis(1500);

/// Maximum queued outbound WebSocket frames per connection before dropping.
const OUT_QUEUE_CAP: usize = 256;

enum Out {
    Text(String),
}

pub(super) fn reply_with(cid: Option<&str>, field: Option<(&str, Json)>) -> String {
    let mut pairs = Vec::with_capacity(2);
    if let Some(c) = cid {
        pairs.push(("cid", Json::str(c)));
    }
    if let Some((k, v)) = field {
        pairs.push((k, v));
    }
    Json::obj(pairs).to_string()
}

pub(super) fn error_reply(cid: Option<&str>, code: i64, message: &str) -> String {
    reply_with(
        cid,
        Some((
            "error",
            Json::obj(vec![
                ("code", Json::int(code)),
                ("message", Json::str(message)),
            ]),
        )),
    )
}

pub(super) fn make_lobby(
    id: String,
    ns: &'static str,
    owner: PeerId,
    max_members: u32,
    permission: Permission,
    label: &str,
) -> Lobby {
    let mut lobby = Lobby::new(ns);
    lobby.id = id;
    lobby.owner = owner;
    lobby.max_members = max_members;
    lobby.permission = permission;
    lobby.join_by_id = true;
    lobby.members.push(Member {
        id: owner,
        attrs: Vec::new(),
    });
    if !label.is_empty() {
        lobby.attrs.push(Attr {
            key: "label".into(),
            value: Value::Str(label.into()),
            public: true,
        });
    }
    lobby
}

fn try_send_out(tx: &SyncSender<Out>, msg: Out) {
    if let Err(TrySendError::Full(_)) = tx.try_send(msg) {
        crate::log!("nakama rt: outbound queue full, dropping frame");
    }
}

#[derive(Clone, Copy)]
enum JoinKind {
    Match { create_on_not_found: bool },
    Party,
}

struct PendingJoin {
    token: u64,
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
    tx: SyncSender<Out>,
    matches: HashSet<String>,
    parties: HashSet<String>,
    channels: HashSet<String>,
    following_status: HashSet<String>,
    follow_all_status: bool,
    tickets: Vec<MatchmakerTicket>,
}

struct RtState {
    next_conn: AtomicU64,
    next_join_token: AtomicU64,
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
            next_join_token: AtomicU64::new(1),
            sockets: Mutex::new("nakama.rt.sockets", HashMap::new()),
            known_matches: Mutex::new("nakama.rt.matches", Vec::new()),
            known_parties: Mutex::new("nakama.rt.parties", Vec::new()),
            pending_searches: Mutex::new("nakama.rt.searches", HashMap::new()),
            pending_joins: Mutex::new("nakama.rt.joins", HashMap::new()),
            delayed_leaves: Mutex::new("nakama.rt.delayed_leaves", Vec::new()),
        }
    }
}

/// Checks capacity and inserts a pending join waiter before `lan.join_by_id` is called,
/// avoiding a register-after-call TOCTOU race with `Event::JoinDone`.
fn register_pending_join(
    joins_lock: &Mutex<HashMap<String, Vec<PendingJoin>>>,
    token: u64,
    lobby_id: &str,
    conn_id: u64,
    cid: Option<&str>,
    session_id: &str,
    kind: JoinKind,
) -> Option<u64> {
    let mut joins = lock_ordered(joins_lock, LockLevel::SdkState, "nakama.rt.joins");
    let make_join = || PendingJoin {
        token,
        conn_id,
        cid: cid.map(String::from),
        session_id: session_id.to_string(),
        kind,
    };
    if let Some(v) = joins.get_mut(lobby_id) {
        if v.len() >= MAX_WAITERS_PER_LOBBY {
            return None;
        }
        v.push(make_join());
        return Some(token);
    }
    if joins.len() < MAX_PENDING_JOINS {
        joins.insert(lobby_id.into(), vec![make_join()]);
        return Some(token);
    }
    None
}

/// Removes a single pending join waiter by token after a failed `lan.join_by_id`.
/// Returns `false` if `Event::JoinDone` (or socket cleanup) already consumed it.
fn rollback_pending_join(
    joins_lock: &Mutex<HashMap<String, Vec<PendingJoin>>>,
    lobby_id: &str,
    token: u64,
) -> bool {
    let mut joins = lock_ordered(joins_lock, LockLevel::SdkState, "nakama.rt.joins");
    let Some(v) = joins.get_mut(lobby_id) else {
        return false;
    };
    let before = v.len();
    v.retain(|w| w.token != token);
    let removed = v.len() < before;
    if v.is_empty() {
        joins.remove(lobby_id);
    }
    removed
}

fn next_join_token() -> u64 {
    state().next_join_token.fetch_add(1, Ordering::Relaxed)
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
    let mut pkts = Vec::with_capacity(PUMP_BATCH);
    loop {
        if let Some(lan) = crate::net::lan_if_started() {
            for ev in crate::net::take(Front::Nakama) {
                handle_lan_event(lan, ev);
            }
            pkts.clear();
            while lan.receive_batch_where_channel(
                PUMP_BATCH,
                |_, s| s == MATCH_SOCK || s == PARTY_SOCK || s == CHAT_SOCK,
                &mut pkts,
            ) > 0
            {
                for pkt in pkts.drain(..) {
                    handle_lan_packet(lan, pkt.peer, &pkt.socket, &pkt.data);
                }
                pkts.clear();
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

fn list_lobbies_rest(
    ns: &'static str,
    cache: &Mutex<Vec<Lobby>>,
    lock_name: &'static str,
    out_key: &'static str,
    empty_body: &str,
    project: impl Fn(&Lobby, &str) -> Json,
) -> (u16, String) {
    ensure_pump();
    let Some(lan) = crate::net::lan() else {
        return (200, empty_body.to_string());
    };
    let sid = lan.search(Query::new(ns));
    register_search(sid, ns);

    let mut seen = HashSet::new();
    let mut items = Vec::new();
    let my_lobbies = lan.my_lobbies(ns);
    let cached = lock_ordered(cache, LockLevel::SdkState, lock_name).clone();
    for lobby in my_lobbies.into_iter().chain(cached) {
        if !seen.insert(lobby.id.clone()) {
            continue;
        }
        let label = lobby_attr_str(&lobby, "label").unwrap_or("");
        items.push(project(&lobby, label));
    }
    (
        200,
        Json::obj(vec![(out_key, Json::Arr(items))]).to_string(),
    )
}

/// REST `GET /v2/match` — returns active LAN matches (plus triggers a fresh LAN search).
pub fn list_matches_rest() -> (u16, String) {
    list_lobbies_rest(
        MATCH_NS,
        &state().known_matches,
        "nakama.rt.matches",
        "matches",
        r#"{"matches":[]}"#,
        |lobby, label| {
            Json::obj(vec![
                ("match_id", Json::str(&lobby.id)),
                ("authoritative", Json::Bool(false)),
                ("label", Json::str(label)),
                ("size", Json::int(lobby.members.len() as i64)),
                ("tick_rate", Json::int(0)),
                ("handler_name", Json::str("")),
            ])
        },
    )
}

/// REST `GET /v2/party` — returns active LAN parties (plus triggers a fresh LAN search).
pub fn list_parties_rest() -> (u16, String) {
    list_lobbies_rest(
        PARTY_NS,
        &state().known_parties,
        "nakama.rt.parties",
        "parties",
        r#"{"parties":[]}"#,
        |lobby, label| {
            Json::obj(vec![
                ("party_id", Json::str(&lobby.id)),
                ("open", Json::Bool(lobby.permission == Permission::Public)),
                ("max_size", Json::int(i64::from(lobby.max_members))),
                ("label", Json::str(label)),
            ])
        },
    )
}

/// WebSocket upgrade handler on plain TCP (`ws://.../ws`).
pub fn serve_plain(conn: TcpStream, req: &Request, pending: Vec<u8>) {
    let _ = conn.set_read_timeout(Some(POLL));
    serve_stream(conn, req, pending);
}

/// Runs a Nakama real-time WebSocket session on an upgraded stream until it closes.
pub fn serve_stream<S: Read + Write>(mut stream: S, req: &Request, pending: Vec<u8>) {
    ensure_pump();
    let Some(head) = handshake_response(req, false) else {
        crate::util::http::write_http_error(
            &mut stream,
            "400 Bad Request",
            r#"{"message":"bad websocket upgrade"}"#,
        );
        return;
    };
    let conn_id = state().next_conn.fetch_add(1, Ordering::Relaxed);
    let session_id = uuid();
    let (tx, rx): (SyncSender<Out>, Receiver<Out>) = mpsc::sync_channel(OUT_QUEUE_CAP);
    {
        let mut sockets = lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
        if sockets.len() >= MAX_SOCKETS {
            drop(sockets);
            crate::log!("nakama rt: socket cap ({MAX_SOCKETS}) reached, rejecting connection");
            crate::util::http::write_http_error(
                &mut stream,
                "503 Service Unavailable",
                r#"{"message":"too many websocket connections"}"#,
            );
            return;
        }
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
    if stream.write_all(head.as_bytes()).is_err() || stream.flush().is_err() {
        lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets").remove(&conn_id);
        return;
    }
    let (uid, _) = local_identity();
    crate::log!("nakama rt: socket {conn_id} open (user={uid})");

    serve_frames(
        &mut stream,
        pending,
        &rx,
        MESSAGE_MAX,
        |s, Out::Text(t)| write_text_frame(s, &t),
        |s, _op, payload| {
            let text = String::from_utf8_lossy(payload);
            if let Some(reply) = handle_envelope(conn_id, &session_id, &text)
                && !write_text_frame(s, &reply)
            {
                return FrameAction::Stop;
            }
            FrameAction::Continue
        },
    );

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
    crate::log!("nakama rt: socket {conn_id} closed");
}

mod handlers;
mod lan_sync;
pub(crate) use handlers::handle_envelope;
use lan_sync::{handle_lan_event, handle_lan_packet, lobby_attr_str};

#[cfg(test)]
mod tests;
