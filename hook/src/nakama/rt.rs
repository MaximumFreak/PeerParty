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
use peerparty_core::{
    Attr, Event, JoinResult, Lan, Lobby, Member, MemberStatus, PeerId, Permission, Query, Value,
};

use crate::https::Request;
use crate::https::tls::TlsStream;
use crate::net::Front;
use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::encoding::{base64, base64_decode, uuid};
use crate::util::json::Json;
use crate::util::time::now_iso;
use crate::util::ws::{
    OP_BINARY, OP_CLOSE, OP_PING, OP_PONG, OP_TEXT, accept_key, frame, parse_frame,
};

use super::auth::{local_identity, local_username};
use super::{
    CHAT_SOCK, MATCH_NS, MATCH_SOCK, MM_NS, PARTY_NS, PARTY_SOCK, peer_from_uuid, peer_uuid,
};

/// WebSocket read poll interval so outbound pushes are delivered promptly.
const POLL: Duration = Duration::from_millis(25);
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
    if searches.len() >= MAX_PENDING_SEARCHES {
        searches.clear();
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
        std::thread::sleep(PUMP_POLL);
    }
}

fn presence_json(peer: PeerId, username: &str, session_id: &str, status: Option<&str>) -> Json {
    let mut fields = vec![
        ("user_id", Json::str(peer_uuid(peer))),
        ("session_id", Json::str(session_id)),
        ("username", Json::str(username)),
        ("persistence", Json::Bool(false)),
    ];
    if let Some(st) = status {
        fields.push(("status", Json::str(st)));
    }
    Json::obj(fields)
}

fn peer_presence_with_name(lan: &Lan, peer: PeerId, my_name: &str) -> Json {
    let owned_name;
    let name = if peer == lan.me() {
        my_name
    } else {
        owned_name = lan.peer_name(peer).unwrap_or_else(|| "Player".to_string());
        &owned_name
    };
    let status = lan
        .presence(peer)
        .into_iter()
        .find(|(k, _)| k == "nakama:status")
        .map(|(_, v)| v);
    let sid = peer_uuid(peer);
    presence_json(peer, name, &sid, status.as_deref())
}

fn peer_presence(lan: &Lan, peer: PeerId) -> Json {
    let my_name = if peer == lan.me() {
        local_username()
    } else {
        String::new()
    };
    peer_presence_with_name(lan, peer, &my_name)
}

fn lobby_attr_str<'a>(lobby: &'a Lobby, key: &str) -> Option<&'a str> {
    lobby.attrs.iter().find_map(|a| {
        if a.key == key {
            match &a.value {
                Value::Str(s) => Some(s.as_str()),
                _ => None,
            }
        } else {
            None
        }
    })
}

fn lobby_to_match_json(lan: &Lan, lobby: &Lobby, my_sid: &str) -> Json {
    let label = lobby_attr_str(lobby, "label").unwrap_or("");
    let presences: Vec<Json> = lobby
        .members
        .iter()
        .map(|m| {
            if m.id == lan.me() {
                presence_json(m.id, &local_username(), my_sid, None)
            } else {
                peer_presence(lan, m.id)
            }
        })
        .collect();
    let self_p = presence_json(lan.me(), &local_username(), my_sid, None);
    Json::obj(vec![
        ("match_id", Json::str(&lobby.id)),
        ("authoritative", Json::Bool(false)),
        ("label", Json::str(label)),
        ("size", Json::int(presences.len() as i64)),
        ("presences", Json::Arr(presences)),
        ("self", self_p),
    ])
}

fn lobby_to_party_json(lan: &Lan, lobby: &Lobby, my_sid: &str) -> Json {
    let open = lobby.permission == Permission::Public;
    let label = lobby_attr_str(lobby, "label").unwrap_or("");
    let presences: Vec<Json> = lobby
        .members
        .iter()
        .map(|m| {
            if m.id == lan.me() {
                presence_json(m.id, &local_username(), my_sid, None)
            } else {
                peer_presence(lan, m.id)
            }
        })
        .collect();
    let leader = if lobby.owner == lan.me() {
        presence_json(lobby.owner, &local_username(), my_sid, None)
    } else {
        peer_presence(lan, lobby.owner)
    };
    let self_p = presence_json(lan.me(), &local_username(), my_sid, None);
    Json::obj(vec![
        ("party_id", Json::str(&lobby.id)),
        ("open", Json::Bool(open)),
        ("max_size", Json::int(i64::from(lobby.max_members))),
        ("self", self_p),
        ("leader", leader),
        ("presences", Json::Arr(presences)),
        ("label", Json::str(label)),
    ])
}

fn push_envelope(tx: &Sender<Out>, key: &str, body: Json) {
    let env = Json::obj(vec![(key, body)]).to_string();
    let _ = tx.send(Out::Text(env));
}

fn handle_lan_event(lan: &Lan, ev: Event) {
    match ev {
        Event::ChanRequest { peer, socket } => {
            if socket == MATCH_SOCK || socket == PARTY_SOCK || socket == CHAT_SOCK {
                lan.accept(peer, &socket);
            }
        }
        Event::PeerJoined(peer) | Event::PresenceChanged(peer) => {
            let pid = peer_uuid(peer);
            let pres = peer_presence(lan, peer);
            let sockets = lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
            for sock in sockets.values() {
                if sock.follow_all_status || sock.following_status.contains(&pid) {
                    push_envelope(
                        &sock.tx,
                        "status_presence_event",
                        Json::obj(vec![("joins", Json::Arr(vec![pres.clone()]))]),
                    );
                }
            }
        }
        Event::PeerLeft(peer) => {
            let pid = peer_uuid(peer);
            let pres = peer_presence(lan, peer);
            let sockets = lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
            for sock in sockets.values() {
                if sock.follow_all_status || sock.following_status.contains(&pid) {
                    push_envelope(
                        &sock.tx,
                        "status_presence_event",
                        Json::obj(vec![("leaves", Json::Arr(vec![pres.clone()]))]),
                    );
                }
            }
        }
        Event::MemberStatus {
            lobby,
            member,
            status,
        } => {
            let pres = peer_presence(lan, member);
            let sockets = lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
            for sock in sockets.values() {
                if sock.matches.contains(&lobby) {
                    let key = if status == MemberStatus::Joined {
                        "joins"
                    } else {
                        "leaves"
                    };
                    push_envelope(
                        &sock.tx,
                        "match_presence_event",
                        Json::obj(vec![
                            ("match_id", Json::str(&lobby)),
                            (key, Json::Arr(vec![pres.clone()])),
                        ]),
                    );
                }
                if sock.parties.contains(&lobby) {
                    if status == MemberStatus::Promoted {
                        push_envelope(
                            &sock.tx,
                            "party_leader",
                            Json::obj(vec![
                                ("party_id", Json::str(&lobby)),
                                ("presence", pres.clone()),
                            ]),
                        );
                    } else {
                        let key = if status == MemberStatus::Joined {
                            "joins"
                        } else {
                            "leaves"
                        };
                        push_envelope(
                            &sock.tx,
                            "party_presence_event",
                            Json::obj(vec![
                                ("party_id", Json::str(&lobby)),
                                (key, Json::Arr(vec![pres.clone()])),
                            ]),
                        );
                    }
                }
            }
        }
        Event::JoinDone { lobby, result } => {
            handle_join_done(lan, &lobby, result);
        }
        Event::SearchDone { search, results } => {
            let ns = lock_ordered(
                &state().pending_searches,
                LockLevel::SdkState,
                "nakama.rt.searches",
            )
            .remove(&search);
            match ns {
                Some(MATCH_NS) => {
                    *lock_ordered(
                        &state().known_matches,
                        LockLevel::SdkState,
                        "nakama.rt.matches",
                    ) = results;
                }
                Some(PARTY_NS) => {
                    *lock_ordered(
                        &state().known_parties,
                        LockLevel::SdkState,
                        "nakama.rt.parties",
                    ) = results;
                }
                Some(MM_NS) => {
                    try_complete_matchmaking(lan, &results);
                }
                _ => {}
            }
        }
        _ => {}
    }
}

fn handle_join_done(lan: &Lan, lobby_id: &str, result: JoinResult) {
    let waiters = lock_ordered(
        &state().pending_joins,
        LockLevel::SdkState,
        "nakama.rt.joins",
    )
    .remove(lobby_id)
    .unwrap_or_default();
    if waiters.is_empty() {
        return;
    }

    if result == JoinResult::Ok
        && let Some(lobby) = lan.lobby(lobby_id)
    {
        let mut replies: Vec<(u64, bool, String)> = Vec::with_capacity(waiters.len());
        for w in waiters {
            let (is_party, reply) = match w.kind {
                JoinKind::Match { .. } => (
                    false,
                    reply_with(
                        w.cid.as_deref(),
                        Some(("match", lobby_to_match_json(lan, &lobby, &w.session_id))),
                    ),
                ),
                JoinKind::Party => (
                    true,
                    reply_with(
                        w.cid.as_deref(),
                        Some(("party", lobby_to_party_json(lan, &lobby, &w.session_id))),
                    ),
                ),
            };
            replies.push((w.conn_id, is_party, reply));
        }
        let mut sockets = lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
        for (conn_id, is_party, reply) in replies {
            if let Some(s) = sockets.get_mut(&conn_id) {
                let set = if is_party {
                    &mut s.parties
                } else {
                    &mut s.matches
                };
                if set.len() < MAX_PER_SOCKET {
                    set.insert(lobby.id.clone());
                }
                let _ = s.tx.send(Out::Text(reply));
            }
        }
        return;
    }

    let wants_create = result == JoinResult::NotFound
        && waiters.iter().any(|w| {
            matches!(
                w.kind,
                JoinKind::Match {
                    create_on_not_found: true
                }
            )
        });
    let created_match = if wants_create {
        let fresh = make_lobby(
            lobby_id.into(),
            MATCH_NS,
            lan.me(),
            64,
            Permission::Public,
            "",
        );
        match lan.create_lobby(fresh) {
            Ok(l) => Some(l),
            Err(_) => lan.lobby(lobby_id),
        }
    } else {
        None
    };

    let mut replies: Vec<(u64, Option<String>, String)> = Vec::with_capacity(waiters.len());
    for w in waiters {
        match w.kind {
            JoinKind::Match {
                create_on_not_found: true,
            } if created_match.is_some() => {
                if let Some(ref lobby) = created_match {
                    let reply = reply_with(
                        w.cid.as_deref(),
                        Some(("match", lobby_to_match_json(lan, lobby, &w.session_id))),
                    );
                    replies.push((w.conn_id, Some(lobby.id.clone()), reply));
                }
            }
            JoinKind::Match { .. } => {
                replies.push((
                    w.conn_id,
                    None,
                    error_reply(w.cid.as_deref(), 4, "match not found"),
                ));
            }
            JoinKind::Party => {
                replies.push((
                    w.conn_id,
                    None,
                    error_reply(w.cid.as_deref(), 4, "party not found"),
                ));
            }
        }
    }
    let mut sockets = lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
    for (conn_id, joined_match, reply) in replies {
        if let Some(s) = sockets.get_mut(&conn_id) {
            if let Some(mid) = joined_match
                && s.matches.len() < MAX_PER_SOCKET
            {
                s.matches.insert(mid);
            }
            let _ = s.tx.send(Out::Text(reply));
        }
    }
}

fn build_matchmaker_matched(ticket: &str, token: &str, users: Vec<Json>, self_user: Json) -> Json {
    // Nakama's MatchmakerMatched uses `oneof id { match_id; token; }`: relayed matches set
    // only `token` so strict protojson decoders never reject a duplicate oneof arm.
    Json::obj(vec![
        ("ticket", Json::str(ticket)),
        ("token", Json::str(token)),
        ("users", Json::Arr(users)),
        ("self", self_user),
    ])
}

fn try_complete_matchmaking(lan: &Lan, found: &[Lobby]) {
    // Resolve local username before locking `sockets` so we never nest `nakama.profile`
    // (`LockLevel::SdkState`) inside `nakama.rt.sockets` (`LockLevel::SdkState`).
    let my_name = local_username();
    let my_pres = peer_presence_with_name(lan, lan.me(), &my_name);
    let mut matches_to_create: Vec<String> = Vec::new();
    let mut mm_to_leave: Vec<(bool, String)> = Vec::new();
    let mut outbound: Vec<(Sender<Out>, Json)> = Vec::new();

    {
        let mut sockets = lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
        for sock in sockets.values_mut() {
            let mut completed = Vec::new();
            for (idx, t) in sock.tickets.iter().enumerate() {
                // Collect all peers searching with a compatible query (including ourselves).
                let mut candidates: Vec<(PeerId, String)> = Vec::new();
                candidates.push((lan.me(), t.lobby_id.clone()));
                for lob in found {
                    if lob.namespace != MM_NS {
                        continue;
                    }
                    let q = lobby_attr_str(lob, "query").unwrap_or("*");
                    if t.query != "*" && q != "*" && t.query != q {
                        continue;
                    }
                    if !candidates.iter().any(|(p, _)| *p == lob.owner) {
                        candidates.push((lob.owner, lob.id.clone()));
                    }
                }
                if candidates.len() >= t.min_count {
                    candidates.sort_by_key(|(p, _)| p.0);
                    candidates.truncate(t.max_count.max(t.min_count));
                    let shared_match_id = candidates
                        .first()
                        .map(|(_, lid)| format!("{lid}.peerparty"))
                        .unwrap_or_else(|| format!("{}.peerparty", uuid()));
                    if candidates.first().is_some_and(|(p, _)| *p == lan.me())
                        && !matches_to_create.contains(&shared_match_id)
                    {
                        matches_to_create.push(shared_match_id.clone());
                    }
                    let has_remote = candidates.iter().any(|(p, _)| *p != lan.me());
                    let users: Vec<Json> = candidates
                        .iter()
                        .map(|(p, _)| {
                            Json::obj(vec![
                                ("presence", peer_presence_with_name(lan, *p, &my_name)),
                                ("string_properties", Json::obj(vec![])),
                                ("numeric_properties", Json::obj(vec![])),
                            ])
                        })
                        .collect();
                    let self_user = Json::obj(vec![
                        ("presence", my_pres.clone()),
                        ("string_properties", Json::obj(vec![])),
                        ("numeric_properties", Json::obj(vec![])),
                    ]);
                    let matched =
                        build_matchmaker_matched(&t.ticket, &shared_match_id, users, self_user);
                    outbound.push((sock.tx.clone(), matched));
                    mm_to_leave.push((has_remote, t.lobby_id.clone()));
                    completed.push(idx);
                }
            }
            for idx in completed.into_iter().rev() {
                sock.tickets.remove(idx);
            }
        }
    }

    // Create deterministic host match lobbies before notifying sockets so remote peers
    // calling `match_join` with the token immediately find the lobby on LAN.
    for mid in matches_to_create {
        let _ = lan.create_lobby(make_lobby(
            mid,
            MATCH_NS,
            lan.me(),
            64,
            Permission::Public,
            "",
        ));
    }
    for (tx, matched) in outbound {
        push_envelope(&tx, "matchmaker_matched", matched);
    }
    let mut delayed = Vec::new();
    for (has_remote, lid) in mm_to_leave {
        if has_remote {
            delayed.push((Instant::now() + MM_LEAVE_GRACE, lid));
        } else {
            let _ = lan.leave(&lid);
        }
    }
    if !delayed.is_empty() {
        let mut dl = lock_ordered(
            &state().delayed_leaves,
            LockLevel::SdkState,
            "nakama.rt.delayed_leaves",
        );
        dl.extend(delayed);
    }
}

/// Wire format for `MATCH_SOCK`: `<match_id>\0<op_code_i64_le><reliable_u8><payload>`
fn encode_match_packet(match_id: &str, op_code: i64, reliable: bool, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(match_id.len() + 10 + payload.len());
    out.extend_from_slice(match_id.as_bytes());
    out.push(0);
    out.extend_from_slice(&op_code.to_le_bytes());
    out.push(u8::from(reliable));
    out.extend_from_slice(payload);
    out
}

fn decode_match_packet(data: &[u8]) -> Option<(&str, i64, bool, &[u8])> {
    let nul = data.iter().position(|&b| b == 0)?;
    let match_id = std::str::from_utf8(&data[..nul]).ok()?;
    let rest = data.get(nul + 1..)?;
    if rest.len() < 9 {
        return None;
    }
    let op_bytes: [u8; 8] = rest[..8].try_into().ok()?;
    let op_code = i64::from_le_bytes(op_bytes);
    let reliable = rest[8] != 0;
    let payload = &rest[9..];
    if payload.len() > MAX_RELAY_PAYLOAD {
        return None;
    }
    Some((match_id, op_code, reliable, payload))
}

/// Wire format for `PARTY_SOCK`: `<party_id>\0<op_code_i64_le><payload>`
fn encode_party_packet(party_id: &str, op_code: i64, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(party_id.len() + 9 + payload.len());
    out.extend_from_slice(party_id.as_bytes());
    out.push(0);
    out.extend_from_slice(&op_code.to_le_bytes());
    out.extend_from_slice(payload);
    out
}

fn decode_party_packet(data: &[u8]) -> Option<(&str, i64, &[u8])> {
    let nul = data.iter().position(|&b| b == 0)?;
    let party_id = std::str::from_utf8(&data[..nul]).ok()?;
    let rest = data.get(nul + 1..)?;
    if rest.len() < 8 {
        return None;
    }
    let op_bytes: [u8; 8] = rest[..8].try_into().ok()?;
    let op_code = i64::from_le_bytes(op_bytes);
    let payload = &rest[8..];
    if payload.len() > MAX_RELAY_PAYLOAD {
        return None;
    }
    Some((party_id, op_code, payload))
}

/// Wire format for `CHAT_SOCK`: `<channel_id>\0<message_id>\0<content_json>`
fn encode_chat_packet(channel_id: &str, message_id: &str, content: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(channel_id.len() + message_id.len() + content.len() + 2);
    out.extend_from_slice(channel_id.as_bytes());
    out.push(0);
    out.extend_from_slice(message_id.as_bytes());
    out.push(0);
    out.extend_from_slice(content.as_bytes());
    out
}

fn decode_chat_packet(data: &[u8]) -> Option<(&str, &str, &str)> {
    let nul1 = data.iter().position(|&b| b == 0)?;
    let channel_id = std::str::from_utf8(&data[..nul1]).ok()?;
    let rest1 = data.get(nul1 + 1..)?;
    let nul2 = rest1.iter().position(|&b| b == 0)?;
    let message_id = std::str::from_utf8(&rest1[..nul2]).ok()?;
    let content_bytes = rest1.get(nul2 + 1..)?;
    if content_bytes.len() > MAX_RELAY_PAYLOAD {
        return None;
    }
    let content = std::str::from_utf8(content_bytes).ok()?;
    Some((channel_id, message_id, content))
}

fn handle_lan_packet(lan: &Lan, peer: PeerId, socket: &str, data: &[u8]) {
    if socket == MATCH_SOCK {
        let Some((match_id, op_code, reliable, payload)) = decode_match_packet(data) else {
            return;
        };
        // Only accept match data from members of the match lobby.
        let is_member = lan
            .lobby(match_id)
            .is_some_and(|l| l.members.iter().any(|m| m.id == peer));
        if !is_member {
            return;
        }
        let msg = Json::obj(vec![
            ("match_id", Json::str(match_id)),
            ("presence", peer_presence(lan, peer)),
            ("op_code", Json::str(op_code.to_string())),
            ("data", Json::str(base64(payload))),
            ("reliable", Json::Bool(reliable)),
        ]);
        let sockets = lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
        for sock in sockets.values() {
            if sock.matches.contains(match_id) {
                push_envelope(&sock.tx, "match_data", msg.clone());
            }
        }
    } else if socket == PARTY_SOCK {
        let Some((party_id, op_code, payload)) = decode_party_packet(data) else {
            return;
        };
        let is_member = lan
            .lobby(party_id)
            .is_some_and(|l| l.members.iter().any(|m| m.id == peer));
        if !is_member {
            return;
        }
        let msg = Json::obj(vec![
            ("party_id", Json::str(party_id)),
            ("presence", peer_presence(lan, peer)),
            ("op_code", Json::str(op_code.to_string())),
            ("data", Json::str(base64(payload))),
        ]);
        let sockets = lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
        for sock in sockets.values() {
            if sock.parties.contains(party_id) {
                push_envelope(&sock.tx, "party_data", msg.clone());
            }
        }
    } else if socket == CHAT_SOCK {
        let Some((channel_id, message_id, content)) = decode_chat_packet(data) else {
            return;
        };
        let now = now_iso();
        let sender_name = lan.peer_name(peer).unwrap_or_else(|| "Player".to_string());
        let msg = Json::obj(vec![
            ("channel_id", Json::str(channel_id)),
            ("message_id", Json::str(message_id)),
            ("code", Json::int(0)),
            ("sender_id", Json::str(peer_uuid(peer))),
            ("username", Json::str(sender_name)),
            ("content", Json::str(content)),
            ("create_time", Json::str(&now)),
            ("update_time", Json::str(&now)),
            ("persistent", Json::Bool(false)),
            ("room_name", Json::str(channel_id)),
        ]);
        let sockets = lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
        for sock in sockets.values() {
            if sock.channels.contains(channel_id) {
                push_envelope(&sock.tx, "channel_message", msg.clone());
            }
        }
    }
}

/// Parses a protojson `int64` field, which clients may send as either a string or number.
fn parse_i64_field(j: &Json, key: &str) -> i64 {
    let val = j.get(key);
    if let Some(s) = val.as_str() {
        s.parse::<i64>().unwrap_or(0)
    } else {
        val.as_i64().unwrap_or(0)
    }
}

fn reply_with(cid: Option<&str>, field: Option<(&str, Json)>) -> String {
    let mut pairs = Vec::new();
    if let Some(c) = cid {
        pairs.push(("cid", Json::str(c)));
    }
    if let Some((k, v)) = field {
        pairs.push((k, v));
    }
    Json::obj(pairs).to_string()
}

fn error_reply(cid: Option<&str>, code: i64, message: &str) -> String {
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

fn make_lobby(
    id: String,
    namespace: &str,
    owner: PeerId,
    max_members: u32,
    permission: Permission,
    label: &str,
) -> Lobby {
    let mut attrs = Vec::new();
    if !label.is_empty() {
        attrs.push(Attr {
            key: "label".into(),
            value: Value::Str(label.into()),
            public: true,
        });
    }
    let mut lobby = Lobby::new(namespace);
    lobby.id = id;
    lobby.owner = owner;
    lobby.max_members = max_members;
    lobby.permission = permission;
    lobby.join_by_id = true;
    lobby.attrs = attrs;
    lobby.members = vec![Member {
        id: owner,
        attrs: Vec::new(),
    }];
    lobby
}

/// Dispatches one Nakama JSON `Envelope` received on WebSocket `conn_id`.
pub(crate) fn handle_envelope(conn_id: u64, session_id: &str, text: &str) -> Option<String> {
    let env = Json::parse(text)?;
    let cid = env.get_str("cid");

    if !env.get("ping").is_null() {
        return Some(reply_with(cid, Some(("pong", Json::obj(vec![])))));
    }

    if !env.get("rpc").is_null() {
        let id = env.get("rpc").get_str("id").unwrap_or("?");
        crate::log::gap("nakama", &format!("rt rpc {id}"));
        return Some(error_reply(cid, 6, "RPC function not found"));
    }

    let Some(lan) = crate::net::lan() else {
        return Some(error_reply(cid, 0, "PeerParty LAN is not running"));
    };

    if !env.get("match_create").is_null() {
        let name = env.get("match_create").get_str("name").unwrap_or_default();
        let match_id = if name.is_empty() {
            format!("{}.peerparty", uuid())
        } else {
            format!("{name}.peerparty")
        };
        let lobby = make_lobby(
            match_id.clone(),
            MATCH_NS,
            lan.me(),
            64,
            Permission::Public,
            name,
        );
        let created = match lan.create_lobby(lobby) {
            Ok(l) => l,
            Err(_) => {
                if let Some(existing) = lan.lobby(&match_id) {
                    existing
                } else {
                    return Some(error_reply(cid, 0, "failed to create match"));
                }
            }
        };
        {
            let mut sockets =
                lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
            if let Some(s) = sockets.get_mut(&conn_id)
                && s.matches.len() < MAX_PER_SOCKET
            {
                s.matches.insert(created.id.clone());
            }
        }
        return Some(reply_with(
            cid,
            Some(("match", lobby_to_match_json(lan, &created, session_id))),
        ));
    }

    if !env.get("match_join").is_null() {
        let mj = env.get("match_join");
        let explicit_id = mj.get_str("match_id").filter(|s| !s.is_empty());
        let is_token = explicit_id.is_none();
        let match_id = explicit_id
            .or_else(|| mj.get_str("token").filter(|s| !s.is_empty()))
            .unwrap_or_default();
        if match_id.is_empty() {
            return Some(error_reply(cid, 3, "match_id or token required"));
        }
        if let Some(lobby) = lan.lobby(match_id) {
            {
                let mut sockets =
                    lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
                if let Some(s) = sockets.get_mut(&conn_id)
                    && s.matches.len() < MAX_PER_SOCKET
                {
                    s.matches.insert(lobby.id.clone());
                }
            }
            return Some(reply_with(
                cid,
                Some(("match", lobby_to_match_json(lan, &lobby, session_id))),
            ));
        }
        if lan.join_by_id(MATCH_NS, match_id).is_ok() {
            let mut joins = lock_ordered(
                &state().pending_joins,
                LockLevel::SdkState,
                "nakama.rt.joins",
            );
            if joins.len() < MAX_PENDING_JOINS || joins.contains_key(match_id) {
                joins.entry(match_id.into()).or_default().push(PendingJoin {
                    conn_id,
                    cid: cid.map(String::from),
                    session_id: session_id.to_string(),
                    kind: JoinKind::Match {
                        create_on_not_found: is_token,
                    },
                });
                return None;
            }
            return Some(error_reply(cid, 0, "too many pending joins"));
        }
        if is_token {
            let fresh = make_lobby(
                match_id.into(),
                MATCH_NS,
                lan.me(),
                64,
                Permission::Public,
                "",
            );
            let lobby = lan.create_lobby(fresh.clone()).unwrap_or(fresh);
            {
                let mut sockets =
                    lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
                if let Some(s) = sockets.get_mut(&conn_id)
                    && s.matches.len() < MAX_PER_SOCKET
                {
                    s.matches.insert(lobby.id.clone());
                }
            }
            return Some(reply_with(
                cid,
                Some(("match", lobby_to_match_json(lan, &lobby, session_id))),
            ));
        }
        return Some(error_reply(cid, 4, "failed to join match"));
    }

    if !env.get("match_leave").is_null() {
        let match_id = env
            .get("match_leave")
            .get_str("match_id")
            .unwrap_or_default();
        {
            let mut sockets =
                lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
            if let Some(s) = sockets.get_mut(&conn_id) {
                s.matches.remove(match_id);
            }
        }
        let _ = lan.leave(match_id);
        return Some(reply_with(cid, None));
    }

    if !env.get("match_data_send").is_null() {
        let mds = env.get("match_data_send");
        let match_id = mds.get_str("match_id").unwrap_or_default();
        let op_code = parse_i64_field(mds, "op_code");
        let reliable = mds.get("reliable").as_bool().unwrap_or(true);
        let raw_data = mds
            .get_str("data")
            .and_then(base64_decode)
            .unwrap_or_default();
        if raw_data.len() <= MAX_RELAY_PAYLOAD
            && let Some(lobby) = lan.lobby(match_id)
        {
            let targets: Vec<PeerId> = {
                let explicit = mds.get("presences").as_arr();
                if explicit.is_empty() {
                    lobby
                        .members
                        .iter()
                        .map(|m| m.id)
                        .filter(|p| *p != lan.me())
                        .collect()
                } else {
                    explicit
                        .iter()
                        .filter_map(|p| p.get_str("user_id").and_then(peer_from_uuid))
                        .filter(|p| *p != lan.me())
                        .collect()
                }
            };
            let pkt = encode_match_packet(match_id, op_code, reliable, &raw_data);
            for peer in targets {
                let _ = lan.send(peer, MATCH_SOCK, 0, &pkt, reliable, true, true);
            }
        }
        return cid.map(|c| reply_with(Some(c), None));
    }

    if !env.get("party_create").is_null() {
        let pc = env.get("party_create");
        let open = pc.get("open").as_bool().unwrap_or(true);
        let max_size = pc.get("max_size").as_u64().unwrap_or(8).clamp(1, 64) as u32;
        let label = pc.get_str("label").unwrap_or_default();
        let party_id = format!("{}.peerparty", uuid());
        let perm = if open {
            Permission::Public
        } else {
            Permission::InviteOnly
        };
        let lobby = make_lobby(party_id.clone(), PARTY_NS, lan.me(), max_size, perm, label);
        let created = lan.create_lobby(lobby.clone()).unwrap_or(lobby);
        {
            let mut sockets =
                lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
            if let Some(s) = sockets.get_mut(&conn_id)
                && s.parties.len() < MAX_PER_SOCKET
            {
                s.parties.insert(created.id.clone());
            }
        }
        return Some(reply_with(
            cid,
            Some(("party", lobby_to_party_json(lan, &created, session_id))),
        ));
    }

    if !env.get("party_join").is_null() {
        let party_id = env
            .get("party_join")
            .get_str("party_id")
            .unwrap_or_default();
        if party_id.is_empty() {
            return Some(error_reply(cid, 3, "party_id required"));
        }
        if let Some(lobby) = lan.lobby(party_id) {
            {
                let mut sockets =
                    lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
                if let Some(s) = sockets.get_mut(&conn_id)
                    && s.parties.len() < MAX_PER_SOCKET
                {
                    s.parties.insert(lobby.id.clone());
                }
            }
            return Some(reply_with(
                cid,
                Some(("party", lobby_to_party_json(lan, &lobby, session_id))),
            ));
        }
        if lan.join_by_id(PARTY_NS, party_id).is_ok() {
            let mut joins = lock_ordered(
                &state().pending_joins,
                LockLevel::SdkState,
                "nakama.rt.joins",
            );
            if joins.len() < MAX_PENDING_JOINS || joins.contains_key(party_id) {
                joins.entry(party_id.into()).or_default().push(PendingJoin {
                    conn_id,
                    cid: cid.map(String::from),
                    session_id: session_id.to_string(),
                    kind: JoinKind::Party,
                });
                return None;
            }
            return Some(error_reply(cid, 0, "too many pending joins"));
        }
        return Some(error_reply(cid, 4, "failed to join party"));
    }

    if !env.get("party_leave").is_null() {
        let party_id = env
            .get("party_leave")
            .get_str("party_id")
            .unwrap_or_default();
        {
            let mut sockets =
                lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
            if let Some(s) = sockets.get_mut(&conn_id) {
                s.parties.remove(party_id);
            }
        }
        let _ = lan.leave(party_id);
        return Some(reply_with(cid, None));
    }

    if !env.get("party_close").is_null() {
        let party_id = env
            .get("party_close")
            .get_str("party_id")
            .unwrap_or_default();
        {
            let mut sockets =
                lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
            if let Some(s) = sockets.get_mut(&conn_id) {
                s.parties.remove(party_id);
            }
        }
        let _ = lan.destroy(party_id);
        return Some(reply_with(cid, None));
    }

    if !env.get("party_promote").is_null() {
        let pp = env.get("party_promote");
        let party_id = pp.get_str("party_id").unwrap_or_default();
        if let Some(uid) = pp.get("presence").get_str("user_id")
            && let Some(target) = peer_from_uuid(uid)
        {
            let _ = lan.promote(party_id, target);
        }
        return Some(reply_with(cid, None));
    }

    if !env.get("party_remove").is_null() {
        let pr = env.get("party_remove");
        let party_id = pr.get_str("party_id").unwrap_or_default();
        if let Some(uid) = pr.get("presence").get_str("user_id")
            && let Some(target) = peer_from_uuid(uid)
        {
            let _ = lan.kick(party_id, target);
        }
        return Some(reply_with(cid, None));
    }

    if !env.get("party_accept").is_null() {
        return Some(reply_with(cid, None));
    }

    if !env.get("party_update").is_null() {
        let pu = env.get("party_update");
        let party_id = pu.get_str("party_id").unwrap_or_default();
        if let Some(mut lobby) = lan.lobby(party_id) {
            if let Some(open) = pu.get("open").as_bool() {
                lobby.permission = if open {
                    Permission::Public
                } else {
                    Permission::InviteOnly
                };
            }
            if let Some(label) = pu.get_str("label") {
                lobby.attrs.retain(|a| a.key != "label");
                lobby.attrs.push(Attr {
                    key: "label".into(),
                    value: Value::Str(label.into()),
                    public: true,
                });
            }
            let _ = lan.update(party_id, Some(&lobby), &[], &[]);
        }
        return Some(reply_with(cid, None));
    }

    if !env.get("party_join_request_list").is_null() {
        let party_id = env
            .get("party_join_request_list")
            .get_str("party_id")
            .unwrap_or_default();
        return Some(reply_with(
            cid,
            Some((
                "party_join_request",
                Json::obj(vec![
                    ("party_id", Json::str(party_id)),
                    ("presences", Json::Arr(Vec::new())),
                ]),
            )),
        ));
    }

    if !env.get("party_data_send").is_null() {
        let pds = env.get("party_data_send");
        let party_id = pds.get_str("party_id").unwrap_or_default();
        let op_code = parse_i64_field(pds, "op_code");
        let raw_data = pds
            .get_str("data")
            .and_then(base64_decode)
            .unwrap_or_default();
        if raw_data.len() <= MAX_RELAY_PAYLOAD
            && let Some(lobby) = lan.lobby(party_id)
        {
            let pkt = encode_party_packet(party_id, op_code, &raw_data);
            for m in &lobby.members {
                if m.id != lan.me() {
                    let _ = lan.send(m.id, PARTY_SOCK, 0, &pkt, true, true, true);
                }
            }
        }
        return cid.map(|c| reply_with(Some(c), None));
    }

    if !env.get("matchmaker_add").is_null() || !env.get("party_matchmaker_add").is_null() {
        let is_party = !env.get("party_matchmaker_add").is_null();
        let mm = if is_party {
            env.get("party_matchmaker_add")
        } else {
            env.get("matchmaker_add")
        };
        let min_count = mm.get("min_count").as_u64().unwrap_or(2).clamp(1, 64) as usize;
        let max_count = mm
            .get("max_count")
            .as_u64()
            .unwrap_or(min_count as u64)
            .clamp(min_count as u64, 64) as usize;
        let query = mm.get_str("query").unwrap_or("*").to_string();
        let party_id = mm.get_str("party_id").map(String::from);
        let ticket = uuid();
        let lobby_id = format!("mm-{}", uuid());
        let mut lobby = make_lobby(
            lobby_id.clone(),
            MM_NS,
            lan.me(),
            max_count as u32,
            Permission::Public,
            "",
        );
        lobby.attrs.push(Attr {
            key: "query".into(),
            value: Value::Str(query.clone()),
            public: true,
        });
        let _ = lan.create_lobby(lobby);
        {
            let mut sockets =
                lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
            if let Some(s) = sockets.get_mut(&conn_id)
                && s.tickets.len() < MAX_PER_SOCKET
            {
                s.tickets.push(MatchmakerTicket {
                    ticket: ticket.clone(),
                    lobby_id,
                    min_count,
                    max_count,
                    query,
                });
            }
        }
        let sid = lan.search(Query::new(MM_NS));
        register_search(sid, MM_NS);

        if is_party {
            return Some(reply_with(
                cid,
                Some((
                    "party_matchmaker_ticket",
                    Json::obj(vec![
                        ("party_id", Json::str(party_id.unwrap_or_default())),
                        ("ticket", Json::str(ticket)),
                    ]),
                )),
            ));
        }
        return Some(reply_with(
            cid,
            Some((
                "matchmaker_ticket",
                Json::obj(vec![("ticket", Json::str(ticket))]),
            )),
        ));
    }

    if !env.get("matchmaker_remove").is_null() || !env.get("party_matchmaker_remove").is_null() {
        let ticket = env
            .get("matchmaker_remove")
            .get_str("ticket")
            .or_else(|| env.get("party_matchmaker_remove").get_str("ticket"))
            .unwrap_or_default();
        let mut to_leave = Vec::new();
        {
            let mut sockets =
                lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
            if let Some(s) = sockets.get_mut(&conn_id) {
                s.tickets.retain(|t| {
                    if t.ticket == ticket {
                        to_leave.push(t.lobby_id.clone());
                        false
                    } else {
                        true
                    }
                });
            }
        }
        for lid in to_leave {
            let _ = lan.leave(&lid);
        }
        return Some(reply_with(cid, None));
    }

    if !env.get("status_follow").is_null() {
        let sf = env.get("status_follow");
        let user_ids: Vec<String> = sf
            .get("user_ids")
            .as_arr()
            .iter()
            .filter_map(|v| v.as_str().map(str::to_ascii_lowercase))
            .collect();
        let usernames: Vec<String> = sf
            .get("usernames")
            .as_arr()
            .iter()
            .filter_map(|v| v.as_str().map(str::to_ascii_lowercase))
            .collect();
        let mut presences = Vec::new();
        let mut resolved_ids = user_ids.clone();
        for (peer, name) in lan.peers() {
            let pid = peer_uuid(peer);
            let want = (user_ids.is_empty() && usernames.is_empty())
                || user_ids.iter().any(|u| u == &pid)
                || usernames.iter().any(|u| u.eq_ignore_ascii_case(&name));
            if want {
                if !usernames.is_empty() && !resolved_ids.contains(&pid) {
                    resolved_ids.push(pid);
                }
                presences.push(peer_presence(lan, peer));
            }
        }
        {
            let mut sockets =
                lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
            if let Some(s) = sockets.get_mut(&conn_id) {
                if user_ids.is_empty() && usernames.is_empty() {
                    s.follow_all_status = true;
                }
                for uid in &resolved_ids {
                    if s.following_status.len() < 256 {
                        s.following_status.insert(uid.clone());
                    }
                }
            }
        }
        return Some(reply_with(
            cid,
            Some((
                "status",
                Json::obj(vec![("presences", Json::Arr(presences))]),
            )),
        ));
    }

    if !env.get("status_unfollow").is_null() {
        let ids: Vec<String> = env
            .get("status_unfollow")
            .get("user_ids")
            .as_arr()
            .iter()
            .filter_map(|v| v.as_str().map(str::to_ascii_lowercase))
            .collect();
        let mut sockets = lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
        if let Some(s) = sockets.get_mut(&conn_id) {
            for id in ids {
                s.following_status.remove(&id);
            }
        }
        return Some(reply_with(cid, None));
    }

    if !env.get("status_update").is_null() {
        let status = env
            .get("status_update")
            .get_str("status")
            .unwrap_or_default()
            .to_string();
        crate::net::set_presence("nakama", vec![("nakama:status".into(), status)]);
        return Some(reply_with(cid, None));
    }

    if !env.get("channel_join").is_null() {
        let cj = env.get("channel_join");
        let target = cj.get_str("target").unwrap_or("default");
        let ch_type = cj.get("type").as_i64().unwrap_or(1);
        let channel_id = format!("{ch_type}.{target}");
        {
            let mut sockets =
                lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
            if let Some(s) = sockets.get_mut(&conn_id)
                && s.channels.len() < MAX_PER_SOCKET
            {
                s.channels.insert(channel_id.clone());
            }
        }
        let self_p = presence_json(lan.me(), &local_username(), session_id, None);
        let mut presences = vec![self_p.clone()];
        for (peer, _) in lan.peers() {
            presences.push(peer_presence(lan, peer));
        }
        return Some(reply_with(
            cid,
            Some((
                "channel",
                Json::obj(vec![
                    ("id", Json::str(&channel_id)),
                    ("presences", Json::Arr(presences)),
                    ("self", self_p),
                    ("room_name", Json::str(target)),
                ]),
            )),
        ));
    }

    if !env.get("channel_leave").is_null() {
        let channel_id = env
            .get("channel_leave")
            .get_str("channel_id")
            .unwrap_or_default();
        let mut sockets = lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
        if let Some(s) = sockets.get_mut(&conn_id) {
            s.channels.remove(channel_id);
        }
        return Some(reply_with(cid, None));
    }

    if !env.get("channel_message_send").is_null() {
        let cms = env.get("channel_message_send");
        let channel_id = cms.get_str("channel_id").unwrap_or_default();
        let content = cms.get_str("content").unwrap_or("{}");
        let message_id = uuid();
        let now = now_iso();
        let sender_name = local_username();
        if content.len() <= MAX_RELAY_PAYLOAD {
            let pkt = encode_chat_packet(channel_id, &message_id, content);
            for (peer, _) in lan.peers() {
                let _ = lan.send(peer, CHAT_SOCK, 0, &pkt, true, true, true);
            }
            let local_msg = Json::obj(vec![
                ("channel_id", Json::str(channel_id)),
                ("message_id", Json::str(&message_id)),
                ("code", Json::int(0)),
                ("sender_id", Json::str(peer_uuid(lan.me()))),
                ("username", Json::str(&sender_name)),
                ("content", Json::str(content)),
                ("create_time", Json::str(&now)),
                ("update_time", Json::str(&now)),
                ("persistent", Json::Bool(false)),
                ("room_name", Json::str(channel_id)),
            ]);
            let sockets = lock_ordered(&state().sockets, LockLevel::SdkState, "nakama.rt.sockets");
            for sock in sockets.values() {
                if sock.channels.contains(channel_id) {
                    push_envelope(&sock.tx, "channel_message", local_msg.clone());
                }
            }
        }
        return Some(reply_with(
            cid,
            Some((
                "channel_message_ack",
                Json::obj(vec![
                    ("channel_id", Json::str(channel_id)),
                    ("message_id", Json::str(message_id)),
                    ("code", Json::int(0)),
                    ("username", Json::str(sender_name)),
                    ("create_time", Json::str(&now)),
                    ("update_time", Json::str(&now)),
                    ("persistent", Json::Bool(false)),
                    ("room_name", Json::str(channel_id)),
                ]),
            )),
        ));
    }

    if !env.get("channel_message_update").is_null() || !env.get("channel_message_remove").is_null()
    {
        return Some(reply_with(cid, None));
    }

    crate::log_gap!("nakama", "rt unknown envelope");
    Some(error_reply(cid, 3, "unsupported realtime command"))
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

/// WebSocket upgrade handler on TLS (`wss://.../ws`).
pub fn serve_tls(tls: TlsStream, req: &Request, pending: Vec<u8>) {
    let _ = tls.set_read_timeout(Some(POLL));
    serve_stream(tls, req, pending);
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

fn serve_stream<S: Read + Write>(mut stream: S, req: &Request, mut pending: Vec<u8>) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn match_party_and_chat_packet_roundtrip_and_bounds() {
        let pkt = encode_match_packet("m1.peerparty", -42, true, b"hello");
        let (mid, op, rel, data) = decode_match_packet(&pkt).expect("decode match");
        assert_eq!(
            (mid, op, rel, data),
            ("m1.peerparty", -42, true, b"hello".as_slice())
        );

        let ppkt = encode_party_packet("p1.peerparty", 7, b"ping");
        let (pid, pop, pdata) = decode_party_packet(&ppkt).expect("decode party");
        assert_eq!((pid, pop, pdata), ("p1.peerparty", 7, b"ping".as_slice()));

        let cpkt = encode_chat_packet("1.global", "msg-1", r#"{"t":"hi"}"#);
        let (cid, mid2, content) = decode_chat_packet(&cpkt).expect("decode chat");
        assert_eq!((cid, mid2, content), ("1.global", "msg-1", r#"{"t":"hi"}"#));

        // Oversized payload is rejected.
        let huge = encode_match_packet("m1", 1, true, &vec![0u8; MAX_RELAY_PAYLOAD + 1]);
        assert!(decode_match_packet(&huge).is_none());
        assert!(decode_match_packet(b"truncated").is_none());
    }

    #[test]
    fn ping_and_rpc_envelopes_reply_with_cid() {
        let pong = handle_envelope(999, "sid-1", r#"{"cid":"7","ping":{}}"#).expect("pong");
        let j = Json::parse(&pong).unwrap();
        assert_eq!(j.get_str("cid"), Some("7"));
        assert!(!j.get("pong").is_null());

        let rpc =
            handle_envelope(999, "sid-1", r#"{"cid":"8","rpc":{"id":"my_fn"}}"#).expect("rpc err");
        let j2 = Json::parse(&rpc).unwrap();
        assert_eq!(j2.get_str("cid"), Some("8"));
        assert_eq!(j2.get("error").get("code").as_i64(), Some(6));
    }

    #[test]
    fn protojson_int64_accepts_string_and_number() {
        let s = Json::parse(r#"{"op_code":"12345"}"#).unwrap();
        let n = Json::parse(r#"{"op_code":67890}"#).unwrap();
        assert_eq!(parse_i64_field(&s, "op_code"), 12345);
        assert_eq!(parse_i64_field(&n, "op_code"), 67890);
    }

    #[test]
    fn ws_message_size_bounds_enforced() {
        assert!(!too_big(MESSAGE_MAX, MESSAGE_MAX + 14));
        assert!(too_big(MESSAGE_MAX + 1, 0));
        assert!(too_big(0, MESSAGE_MAX + 15));
    }

    #[test]
    fn matchmaker_matched_sets_only_token_oneof_arm() {
        let matched = build_matchmaker_matched(
            "ticket-1",
            "mm-abc.peerparty",
            Vec::new(),
            Json::obj(vec![]),
        );
        assert_eq!(matched.get_str("ticket"), Some("ticket-1"));
        assert_eq!(matched.get_str("token"), Some("mm-abc.peerparty"));
        assert!(matched.get("match_id").is_null());
    }
}
