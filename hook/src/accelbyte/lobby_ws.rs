//! AccelByte Lobby WebSocket (`/lobby/`), newline-delimited `key: value\n` text protocol,
//! and background LAN event/packet/matchmaking pump (`Front::AccelByte`).

use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};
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
use crate::util::encoding::{base64, random_text, uuid};
use crate::util::json::Json;
use crate::util::time::now_iso;
use crate::util::ws::{
    OP_BINARY, OP_CLOSE, OP_PING, OP_PONG, OP_TEXT, accept_key, frame, parse_frame,
};

use super::auth::{active_namespace, local_identity, peer_from_user_id, peer_user_id};
use super::{CHAT_SOCK, GAME_SESSION_NS, MM_NS, NOTIF_SOCK, PARTY_NS, SIG_SOCK};

/// WebSocket read poll interval.
const POLL: Duration = Duration::from_millis(25);
/// Background LAN pump interval.
const PUMP_POLL: Duration = Duration::from_millis(20);
/// Matchmaking poll interval while tickets are active.
const MM_POLL_EVERY: Duration = Duration::from_millis(500);
/// Grace period before leaving a matched `MM_NS` lobby so late peers can see it.
const MM_LEAVE_GRACE: Duration = Duration::from_millis(1500);
/// Maximum assembled WebSocket message size (1 MiB).
const MESSAGE_MAX: usize = 1 << 20;
/// Maximum payload bytes relayed over LAN P2P channels.
const MAX_RELAY_PAYLOAD: usize = 64 * 1024;
/// Bounds for internal state tables.
const MAX_SOCKETS: usize = 32;
const MAX_PENDING_JOINS: usize = 64;
const MAX_WAITERS_PER_LOBBY: usize = 16;
const MAX_PENDING_SEARCHES: usize = 128;
const MAX_EARLY_SEARCHES: usize = 32;
const EARLY_SEARCH_TTL: Duration = Duration::from_secs(5);
const MAX_TICKETS: usize = 32;
const MAX_TRACKED_LOBBIES: usize = 64;
const MAX_SESSION_ATTRS: usize = 64;
const MAX_FRIENDS: usize = 256;

const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

enum Out {
    Text(String),
}

#[derive(Clone)]
pub struct MatchTicket {
    pub ticket_id: String,
    pub match_pool: String,
    pub namespace: String,
    pub lobby_id: String,
    pub created_at: String,
    pub min_players: usize,
    pub max_players: usize,
    pub attributes_json: String,
    pub matched_session_id: Option<String>,
}

#[derive(Default)]
struct LobbyState {
    sockets: HashMap<u64, Sender<Out>>,
    /// One-shot waiters for HTTP `POST .../join` waiting on `Event::JoinDone`.
    join_waiters: HashMap<String, Vec<(u64, Sender<JoinResult>)>>,
    /// One-shot waiters for HTTP `POST .../gamesessions` or `join/code` waiting on `Event::SearchDone`.
    search_waiters: HashMap<u64, Sender<Vec<Lobby>>>,
    /// `Event::SearchDone` results that arrived before `register_search_waiter` ran
    /// (e.g. synchronous solo search completion when no peers are connected).
    early_searches: HashMap<u64, (Instant, Vec<Lobby>)>,
    /// Search IDs initiated by the background matchmaker pump.
    mm_searches: HashSet<u64>,
    /// Active Match2 tickets keyed by `ticket_id`.
    tickets: HashMap<String, MatchTicket>,
    /// Matched `MM_NS` lobbies scheduled to be left after `MM_LEAVE_GRACE`.
    pending_mm_leaves: Vec<(Instant, String)>,
    /// Game session and party IDs created or joined locally (so `INVITE_ONLY` lobbies
    /// still appear in `users/me/gamesessions` and `users/me/parties`).
    joined_sessions: HashSet<String>,
    joined_parties: HashSet<String>,
    /// Local user presence availability (`offline` / `online` / `busy` / `invisible`) and activity.
    availability: String,
    activity: String,
    /// Lobby session attributes (`setSessionAttributeRequest`).
    session_attrs: HashMap<String, String>,
    /// Explicitly added/accepted friend user IDs (in addition to live LAN peers).
    friends: HashSet<String>,
    /// Active legacy Lobby party ID (if created/joined via WebSocket).
    ws_party_id: Option<String>,
}

fn state() -> &'static Mutex<LobbyState> {
    static STATE: OnceLock<Mutex<LobbyState>> = OnceLock::new();
    STATE.get_or_init(|| {
        let s = LobbyState {
            availability: "online".to_string(),
            ..LobbyState::default()
        };
        Mutex::new("accelbyte.lobby_ws", s)
    })
}

fn next_conn_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Generates a random 6-character uppercase join code for game sessions and parties.
pub fn generate_join_code() -> String {
    random_text(6, CODE_ALPHABET)
}

/// Parses an AccelByte Lobby WebSocket newline-delimited `key: value\n` message.
pub fn parse_lobby_message(text: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            map.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    map
}

/// Encodes `(key, value)` pairs into AccelByte's `key: value\n` wire format.
pub fn encode_lobby_message(fields: &[(&str, &str)]) -> String {
    let mut out = String::new();
    for (k, v) in fields {
        let clean: String = v.chars().filter(|c| *c != '\r' && *c != '\n').collect();
        out.push_str(k);
        out.push_str(": ");
        out.push_str(&clean);
        out.push('\n');
    }
    out
}

/// Broadcasts a raw AccelByte Lobby text message to all connected WebSockets.
pub fn broadcast_raw(msg: String) {
    let txs: Vec<Sender<Out>> = {
        let st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
        st.sockets.values().cloned().collect()
    };
    for tx in txs {
        let _ = tx.send(Out::Text(msg.clone()));
    }
}

/// Pushes an AccelByte `messageNotif` (used by Session v1 and Match2 v1 notifications)
/// with `topic` and base64-encoded JSON `payload` to all connected Lobby WebSockets.
pub fn push_message_notif(topic: &str, payload: &Json) {
    let id = uuid();
    let encoded_payload = base64(payload.to_string().as_bytes());
    let sent_at = now_iso();
    let msg = encode_lobby_message(&[
        ("type", "messageNotif"),
        ("id", &id),
        ("topic", topic),
        ("payload", &encoded_payload),
        ("sentAt", &sent_at),
    ]);
    broadcast_raw(msg);
}

/// RAII guard for a pending `Event::JoinDone` waiter; removes the waiter on drop so
/// timeouts or `join_by_id` errors never leak entries.
pub struct JoinWaiter {
    lobby_id: String,
    token: u64,
    rx: Receiver<JoinResult>,
}

impl JoinWaiter {
    pub fn recv_timeout(&self, timeout: Duration) -> Result<JoinResult, mpsc::RecvTimeoutError> {
        self.rx.recv_timeout(timeout)
    }
}

impl Drop for JoinWaiter {
    fn drop(&mut self) {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
        if let Some(list) = st.join_waiters.get_mut(&self.lobby_id) {
            list.retain(|(tok, _)| *tok != self.token);
            if list.is_empty() {
                st.join_waiters.remove(&self.lobby_id);
            }
        }
    }
}

/// RAII guard for a pending `Event::SearchDone` waiter; removes the waiter on drop so
/// timeouts never leak entries.
pub struct SearchWaiter {
    search_id: u64,
    rx: Receiver<Vec<Lobby>>,
}

impl SearchWaiter {
    pub fn recv_timeout(&self, timeout: Duration) -> Result<Vec<Lobby>, mpsc::RecvTimeoutError> {
        self.rx.recv_timeout(timeout)
    }
}

impl Drop for SearchWaiter {
    fn drop(&mut self) {
        lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws")
            .search_waiters
            .remove(&self.search_id);
    }
}

/// Registers a bounded one-shot waiter for `Event::JoinDone` on `lobby_id`.
pub fn register_join_waiter(lobby_id: &str) -> JoinWaiter {
    let token = next_conn_id();
    let (tx, rx) = mpsc::channel();
    let mut st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
    if st.join_waiters.len() >= MAX_PENDING_JOINS
        && !st.join_waiters.contains_key(lobby_id)
        && let Some(first) = st.join_waiters.keys().next().cloned()
    {
        st.join_waiters.remove(&first);
    }
    let list = st.join_waiters.entry(lobby_id.to_string()).or_default();
    if list.len() >= MAX_WAITERS_PER_LOBBY {
        list.remove(0);
    }
    list.push((token, tx));
    JoinWaiter {
        lobby_id: lobby_id.to_string(),
        token,
        rx,
    }
}

/// Registers a bounded one-shot waiter for `Event::SearchDone` on `search_id`.
///
/// If `Event::SearchDone` already arrived before registration (e.g. a synchronous solo
/// search with no connected peers), the buffered results are delivered immediately.
pub fn register_search_waiter(search_id: u64) -> SearchWaiter {
    let (tx, rx) = mpsc::channel();
    let early = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
        if let Some((_, results)) = st.early_searches.remove(&search_id) {
            Some(results)
        } else {
            if st.search_waiters.len() >= MAX_PENDING_SEARCHES
                && let Some(first) = st.search_waiters.keys().next().copied()
            {
                st.search_waiters.remove(&first);
            }
            st.search_waiters.insert(search_id, tx.clone());
            None
        }
    };
    if let Some(results) = early {
        let _ = tx.send(results);
    }
    SearchWaiter { search_id, rx }
}

/// Records a locally created or joined game session or party ID.
pub fn note_joined_lobby(is_party: bool, lobby_id: &str) {
    let mut st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
    let set = if is_party {
        &mut st.joined_parties
    } else {
        &mut st.joined_sessions
    };
    if set.len() < MAX_TRACKED_LOBBIES {
        set.insert(lobby_id.to_string());
    }
}

/// Removes a game session or party ID from local tracking.
pub fn forget_joined_lobby(is_party: bool, lobby_id: &str) {
    let mut st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
    if is_party {
        st.joined_parties.remove(lobby_id);
    } else {
        st.joined_sessions.remove(lobby_id);
    }
}

/// Returns tracked local game session or party IDs.
pub fn tracked_lobbies(is_party: bool) -> Vec<String> {
    let st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
    if is_party {
        st.joined_parties.iter().cloned().collect()
    } else {
        st.joined_sessions.iter().cloned().collect()
    }
}

/// Stores a Match2 ticket and schedules matchmaking discovery.
///
/// Prunes already-matched tickets when the table is full so completed matches never
/// permanently block future matchmaking.
pub fn insert_match_ticket(ticket: MatchTicket) -> bool {
    let mut st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
    if st.tickets.len() >= MAX_TICKETS {
        st.tickets.retain(|_, t| t.matched_session_id.is_none());
    }
    if st.tickets.len() >= MAX_TICKETS {
        return false;
    }
    st.tickets.insert(ticket.ticket_id.clone(), ticket);
    true
}

/// Returns all active local Match2 tickets.
pub fn list_match_tickets() -> Vec<MatchTicket> {
    lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws")
        .tickets
        .values()
        .cloned()
        .collect()
}

/// Returns a single Match2 ticket by ID.
pub fn get_match_ticket(ticket_id: &str) -> Option<MatchTicket> {
    lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws")
        .tickets
        .get(ticket_id)
        .cloned()
}

/// Removes a Match2 ticket and returns its backing `MM_NS` lobby ID if present.
pub fn remove_match_ticket(ticket_id: &str) -> Option<MatchTicket> {
    lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws")
        .tickets
        .remove(ticket_id)
}

/// Adds or removes a friend ID from the local friend list.
pub fn mutate_friend(user_id: &str, add: bool) {
    let uid = user_id.trim().to_ascii_lowercase();
    if uid.is_empty() || uid.len() > 64 {
        return;
    }
    let mut st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
    if add {
        if st.friends.len() < MAX_FRIENDS {
            st.friends.insert(uid);
        }
    } else {
        st.friends.remove(&uid);
    }
}

/// Returns the combined set of explicit friend IDs and currently visible LAN peers.
pub fn all_friend_ids() -> Vec<String> {
    let mut ids: HashSet<String> = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws")
        .friends
        .clone();
    if let Some(lan) = crate::net::lan() {
        for (peer, _) in lan.peers() {
            ids.insert(peer_user_id(peer));
        }
    }
    let mut out: Vec<String> = ids.into_iter().collect();
    out.sort();
    out
}

/// Returns `(availability, activity)` for the local user.
pub fn local_presence() -> (String, String) {
    let st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
    (st.availability.clone(), st.activity.clone())
}

/// Ensures the background `Front::AccelByte` LAN pump thread is running.
pub fn ensure_pump() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        crate::net::subscribe(Front::AccelByte);
        if let Err(e) = std::thread::Builder::new()
            .name("peerparty-accelbyte-pump".into())
            .spawn(pump_loop)
        {
            crate::log!("accelbyte: could not start event pump: {e}");
        }
    });
}

fn pump_loop() {
    let mut last_mm_poll = Instant::now();
    loop {
        if let Some(lan) = crate::net::lan_if_started() {
            for ev in crate::net::take(Front::AccelByte) {
                handle_lan_event(lan, ev);
            }
            while let Some(pkt) =
                lan.receive_where(None, |s| s == CHAT_SOCK || s == SIG_SOCK || s == NOTIF_SOCK)
            {
                handle_lan_packet(pkt.peer, &pkt.socket, &pkt.data);
            }

            // Flush expired matched MM_NS lobbies outside any SdkState lock.
            let due_leaves: Vec<String> = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
                let now = Instant::now();
                let mut due = Vec::new();
                st.pending_mm_leaves.retain(|(at, lid)| {
                    if *at <= now {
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

            // Periodically poll MM_NS while Match2 tickets are open.
            if last_mm_poll.elapsed() >= MM_POLL_EVERY {
                last_mm_poll = Instant::now();
                let has_open_ticket = {
                    let st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
                    st.tickets.values().any(|t| t.matched_session_id.is_none())
                };
                if has_open_ticket {
                    let sid = lan.search(Query::new(MM_NS));
                    let mut st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
                    if st.mm_searches.len() < MAX_PENDING_SEARCHES {
                        st.mm_searches.insert(sid);
                    }
                }
            }
        }
        std::thread::sleep(PUMP_POLL);
    }
}

fn handle_lan_event(lan: &Lan, ev: Event) {
    match ev {
        Event::ChanRequest { peer, socket } => {
            if socket == CHAT_SOCK || socket == SIG_SOCK || socket == NOTIF_SOCK {
                lan.accept(peer, &socket);
            }
        }
        Event::JoinDone { lobby, result } => {
            let waiters = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
                st.join_waiters.remove(&lobby)
            };
            if let Some(list) = waiters {
                for (_, tx) in list {
                    let _ = tx.send(result);
                }
            }
            if result == JoinResult::Ok {
                notify_lobby_updated(lan, &lobby);
            }
        }
        Event::SearchDone { search, results } => {
            let action = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
                if let Some(tx) = st.search_waiters.remove(&search) {
                    Some(Ok(tx))
                } else if st.mm_searches.remove(&search) {
                    Some(Err(()))
                } else {
                    let now = Instant::now();
                    st.early_searches
                        .retain(|_, (at, _)| now.duration_since(*at) < EARLY_SEARCH_TTL);
                    if st.early_searches.len() >= MAX_EARLY_SEARCHES
                        && let Some(first) = st.early_searches.keys().next().copied()
                    {
                        st.early_searches.remove(&first);
                    }
                    st.early_searches.insert(search, (now, results.clone()));
                    None
                }
            };
            match action {
                Some(Ok(tx)) => {
                    let _ = tx.send(results);
                }
                Some(Err(())) => {
                    try_complete_matchmaking(lan, &results);
                }
                None => {}
            }
        }
        Event::LobbyUpdated { lobby } => {
            notify_lobby_updated(lan, &lobby);
        }
        Event::MemberStatus {
            lobby,
            member,
            status,
        } => {
            notify_lobby_updated(lan, &lobby);
            let uid = peer_user_id(member);
            let is_ws_party = {
                let st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
                st.ws_party_id.as_deref() == Some(lobby.as_str())
            };
            if is_ws_party {
                let kind = if status == MemberStatus::Joined {
                    "partyJoinNotif"
                } else {
                    "partyLeaveNotif"
                };
                let msg = encode_lobby_message(&[("type", kind), ("userId", &uid)]);
                broadcast_raw(msg);
            }
        }
        Event::PeerJoined(peer) | Event::PresenceChanged(peer) => {
            let uid = peer_user_id(peer);
            let now = now_iso();
            let msg = encode_lobby_message(&[
                ("type", "userStatusNotif"),
                ("userID", &uid),
                ("availability", "online"),
                ("activity", ""),
                ("lastSeenAt", &now),
            ]);
            broadcast_raw(msg);
        }
        Event::PeerLeft(peer) => {
            let uid = peer_user_id(peer);
            let now = now_iso();
            let msg = encode_lobby_message(&[
                ("type", "userStatusNotif"),
                ("userID", &uid),
                ("availability", "offline"),
                ("activity", ""),
                ("lastSeenAt", &now),
            ]);
            broadcast_raw(msg);
        }
        _ => {}
    }
}

fn notify_lobby_updated(lan: &Lan, lobby_id: &str) {
    let Some(lobby) = lan.lobby(lobby_id) else {
        return;
    };
    let ns = active_namespace();
    if lobby.namespace == GAME_SESSION_NS {
        let payload = Json::obj(vec![
            ("SessionID", Json::str(&lobby.id)),
            (
                "Session",
                super::session::lobby_to_game_session_json(&ns, &lobby),
            ),
        ]);
        push_message_notif("OnSessionMembersChanged", &payload);
    } else if lobby.namespace == PARTY_NS {
        let payload = Json::obj(vec![
            ("PartyID", Json::str(&lobby.id)),
            ("Party", super::session::lobby_to_party_json(&ns, &lobby)),
        ]);
        push_message_notif("OnPartyMembersChanged", &payload);
    }
}

/// Converges Match2 tickets in `MM_NS` onto a deterministic game session lobby when
/// enough peers sharing the same `matchPool` are present.
fn try_complete_matchmaking(lan: &Lan, found: &[Lobby]) {
    let open_tickets: Vec<MatchTicket> = {
        let st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
        st.tickets
            .values()
            .filter(|t| t.matched_session_id.is_none())
            .cloned()
            .collect()
    };
    if open_tickets.is_empty() {
        return;
    }

    let me = lan.me();

    for ticket in open_tickets {
        let mut peers: Vec<(PeerId, String)> = Vec::new();
        for l in found {
            if l.namespace != MM_NS {
                continue;
            }
            let pool = l
                .attr("match_pool")
                .map(|a| a.value.text())
                .unwrap_or_default();
            if pool != ticket.match_pool {
                continue;
            }
            let tid = l
                .attr("ticket_id")
                .map(|a| a.value.text())
                .unwrap_or_else(|| l.id.clone());
            if !peers.iter().any(|(p, _)| *p == l.owner) {
                peers.push((l.owner, tid));
            }
        }
        if !peers.iter().any(|(p, _)| *p == me) {
            peers.push((me, ticket.ticket_id.clone()));
        }
        if peers.len() < ticket.min_players.max(1) {
            continue;
        }
        peers.sort_by_key(|(p, _)| p.0);
        peers.truncate(ticket.max_players.max(2));

        let mut hash_input = format!("accelbyte.mm:{}:", ticket.match_pool).into_bytes();
        for (p, _) in &peers {
            hash_input.extend_from_slice(&p.0);
        }
        let session_id =
            crate::util::encoding::hex(&crate::util::crypto::sha256(&hash_input)[..16]);
        let is_host = peers.first().is_some_and(|(p, _)| *p == me);

        // Lowest PeerId proactively creates the matched game session lobby.
        if is_host && lan.lobby(&session_id).is_none() {
            let mut lobby = Lobby::new(GAME_SESSION_NS);
            lobby.id = session_id.clone();
            lobby.owner = me;
            lobby.max_members = ticket.max_players as u32;
            lobby.permission = Permission::Public;
            lobby.join_by_id = true;
            lobby.attrs = vec![
                Attr {
                    key: "match_pool".into(),
                    value: Value::Str(ticket.match_pool.clone()),
                    public: true,
                },
                Attr {
                    key: "code".into(),
                    value: Value::Str(generate_join_code()),
                    public: true,
                },
            ];
            lobby.members = vec![Member {
                id: me,
                attrs: Vec::new(),
            }];
            let _ = lan.create_lobby(lobby);
            note_joined_lobby(false, &session_id);
        }

        let matched_now = {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
            let leave_lobby = st.tickets.get_mut(&ticket.ticket_id).and_then(|t| {
                if t.matched_session_id.is_some() {
                    None
                } else {
                    t.matched_session_id = Some(session_id.clone());
                    Some(t.lobby_id.clone())
                }
            });
            if let Some(lid) = leave_lobby {
                st.pending_mm_leaves
                    .push((Instant::now() + MM_LEAVE_GRACE, lid));
                true
            } else {
                false
            }
        };

        if matched_now {
            let ticket_ids: Vec<Json> = peers.iter().map(|(_, tid)| Json::str(tid)).collect();
            let match_payload = Json::obj(vec![
                ("ID", Json::str(&session_id)),
                ("MatchPool", Json::str(&ticket.match_pool)),
                ("Namespace", Json::str(&ticket.namespace)),
                ("Tickets", Json::Arr(ticket_ids)),
                ("CreatedAt", Json::str(now_iso())),
            ]);
            push_message_notif("OnMatchFound", &match_payload);

            let invite_payload = Json::obj(vec![
                ("SessionID", Json::str(&session_id)),
                ("SenderID", Json::str(peer_user_id(peers[0].0))),
                ("Namespace", Json::str(&ticket.namespace)),
            ]);
            push_message_notif("OnSessionInvited", &invite_payload);
        }
    }
}

fn handle_lan_packet(peer: PeerId, sock: &str, data: &[u8]) {
    if data.len() > MAX_RELAY_PAYLOAD {
        return;
    }
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let Some(json) = Json::parse(text) else {
        return;
    };
    let from_uid = peer_user_id(peer);
    match sock {
        CHAT_SOCK => {
            let kind = json.get_str("kind").unwrap_or("channel");
            let payload = json.get_str("payload").unwrap_or("");
            let received_at = now_iso();
            let id = uuid();
            match kind {
                "personal" => {
                    let msg = encode_lobby_message(&[
                        ("type", "personalChatNotif"),
                        ("id", &id),
                        ("from", &from_uid),
                        ("payload", payload),
                        ("receivedAt", &received_at),
                    ]);
                    broadcast_raw(msg);
                }
                "party" => {
                    let msg = encode_lobby_message(&[
                        ("type", "partyChatNotif"),
                        ("id", &id),
                        ("from", &from_uid),
                        ("payload", payload),
                        ("receivedAt", &received_at),
                    ]);
                    broadcast_raw(msg);
                }
                _ => {
                    let slug = json.get_str("channelSlug").unwrap_or("default-channel");
                    let msg = encode_lobby_message(&[
                        ("type", "channelChatNotif"),
                        ("from", &from_uid),
                        ("channelSlug", slug),
                        ("payload", payload),
                        ("sentAt", &received_at),
                    ]);
                    broadcast_raw(msg);
                }
            }
        }
        SIG_SOCK => {
            let message = json.get_str("message").unwrap_or("");
            let msg = encode_lobby_message(&[
                ("type", "signalingP2PNotif"),
                ("destinationId", &from_uid),
                ("message", message),
            ]);
            broadcast_raw(msg);
        }
        NOTIF_SOCK => {
            let topic = json.get_str("topic").unwrap_or("OnSessionInvited");
            let payload = json.get("payload");
            push_message_notif(topic, payload);
        }
        _ => {}
    }
}

/// Handles one incoming AccelByte Lobby WebSocket text message and returns an optional
/// immediate reply message.
pub(crate) fn handle_lobby_message(text: &str) -> Option<String> {
    let fields = parse_lobby_message(text);
    let msg_type = fields.get("type").map(String::as_str).unwrap_or("");
    let id = fields.get("id").map(String::as_str).unwrap_or("");

    match msg_type {
        "heartbeat" => None,
        "offlineNotificationRequest" => Some(encode_lobby_message(&[
            ("type", "offlineNotificationResponse"),
            ("id", id),
            ("code", "0"),
        ])),
        "listOfFriendsRequest" => {
            let friends = all_friend_ids().join(",");
            let list = format!("[{friends}]");
            Some(encode_lobby_message(&[
                ("type", "listOfFriendsResponse"),
                ("id", id),
                ("code", "0"),
                ("friendsId", &list),
            ]))
        }
        "listIncomingFriendsRequest" => Some(encode_lobby_message(&[
            ("type", "listIncomingFriendsResponse"),
            ("id", id),
            ("code", "0"),
            ("friendsId", "[]"),
        ])),
        "listOutgoingFriendsRequest" => Some(encode_lobby_message(&[
            ("type", "listOutgoingFriendsResponse"),
            ("id", id),
            ("code", "0"),
            ("friendsId", "[]"),
        ])),
        "friendsStatusRequest" => {
            let friends = all_friend_ids();
            let avail: Vec<&str> = friends.iter().map(|_| "online").collect();
            let act: Vec<&str> = friends.iter().map(|_| "").collect();
            let seen_now = now_iso();
            let seen: Vec<&str> = friends.iter().map(|_| seen_now.as_str()).collect();
            let f_str = format!("[{}]", friends.join(","));
            let a_str = format!("[{}]", avail.join(","));
            let act_str = format!("[{}]", act.join(","));
            let s_str = format!("[{}]", seen.join(","));
            Some(encode_lobby_message(&[
                ("type", "friendsStatusResponse"),
                ("id", id),
                ("code", "0"),
                ("friendsId", &f_str),
                ("availability", &a_str),
                ("activity", &act_str),
                ("lastSeenAt", &s_str),
            ]))
        }
        "setUserStatusRequest" => {
            let avail = fields
                .get("availability")
                .map(String::as_str)
                .unwrap_or("online");
            let act = fields.get("activity").map(String::as_str).unwrap_or("");
            {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
                st.availability = avail.chars().take(32).collect();
                st.activity = act.chars().take(128).collect();
            }
            Some(encode_lobby_message(&[
                ("type", "setUserStatusResponse"),
                ("id", id),
                ("code", "0"),
            ]))
        }
        "setSessionAttributeRequest" => {
            let key = fields.get("key").map(String::as_str).unwrap_or("");
            let val = fields.get("value").map(String::as_str).unwrap_or("");
            if !key.is_empty() && key.len() <= 128 && val.len() <= 1024 {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
                if st.session_attrs.len() < MAX_SESSION_ATTRS || st.session_attrs.contains_key(key)
                {
                    st.session_attrs.insert(key.to_string(), val.to_string());
                }
            }
            Some(encode_lobby_message(&[
                ("type", "setSessionAttributeResponse"),
                ("id", id),
                ("code", "0"),
            ]))
        }
        "getSessionAttributeRequest" => {
            let key = fields.get("key").map(String::as_str).unwrap_or("");
            let val = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws")
                .session_attrs
                .get(key)
                .cloned()
                .unwrap_or_default();
            Some(encode_lobby_message(&[
                ("type", "getSessionAttributeResponse"),
                ("id", id),
                ("code", "0"),
                ("value", &val),
            ]))
        }
        "getAllSessionAttributeRequest" => {
            let attrs_json = {
                let st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
                let pairs: Vec<(String, Json)> = st
                    .session_attrs
                    .iter()
                    .map(|(k, v)| (k.clone(), Json::str(v)))
                    .collect();
                Json::Obj(pairs).to_string()
            };
            Some(encode_lobby_message(&[
                ("type", "getAllSessionAttributeResponse"),
                ("id", id),
                ("code", "0"),
                ("attributes", &attrs_json),
            ]))
        }
        "joinDefaultChannelRequest" => Some(encode_lobby_message(&[
            ("type", "joinDefaultChannelResponse"),
            ("id", id),
            ("code", "0"),
            ("channelSlug", "default-channel"),
        ])),
        "channelChatRequest" => {
            let slug = fields
                .get("channelSlug")
                .map(String::as_str)
                .unwrap_or("default-channel");
            let payload = fields.get("payload").map(String::as_str).unwrap_or("");
            let pkt = Json::obj(vec![
                ("kind", Json::str("channel")),
                ("channelSlug", Json::str(slug)),
                ("payload", Json::str(payload)),
            ])
            .to_string();
            if pkt.len() <= MAX_RELAY_PAYLOAD
                && let Some(lan) = crate::net::lan()
            {
                for (peer, _) in lan.peers() {
                    let _ = lan.send(peer, CHAT_SOCK, 0, pkt.as_bytes(), true, true, true);
                }
            }
            Some(encode_lobby_message(&[
                ("type", "channelChatResponse"),
                ("id", id),
                ("code", "0"),
            ]))
        }
        "personalChatRequest" => {
            let to = fields.get("to").map(String::as_str).unwrap_or("");
            let payload = fields.get("payload").map(String::as_str).unwrap_or("");
            let pkt = Json::obj(vec![
                ("kind", Json::str("personal")),
                ("payload", Json::str(payload)),
            ])
            .to_string();
            if pkt.len() <= MAX_RELAY_PAYLOAD
                && let Some(target) = peer_from_user_id(to)
                && let Some(lan) = crate::net::lan()
            {
                let _ = lan.send(target, CHAT_SOCK, 0, pkt.as_bytes(), true, true, true);
            }
            Some(encode_lobby_message(&[
                ("type", "personalChatResponse"),
                ("id", id),
                ("code", "0"),
            ]))
        }
        "partyChatRequest" => {
            let payload = fields.get("payload").map(String::as_str).unwrap_or("");
            let pkt = Json::obj(vec![
                ("kind", Json::str("party")),
                ("payload", Json::str(payload)),
            ])
            .to_string();
            if pkt.len() <= MAX_RELAY_PAYLOAD
                && let Some(lan) = crate::net::lan()
            {
                for (peer, _) in lan.peers() {
                    let _ = lan.send(peer, CHAT_SOCK, 0, pkt.as_bytes(), true, true, true);
                }
            }
            Some(encode_lobby_message(&[
                ("type", "partyChatResponse"),
                ("id", id),
                ("code", "0"),
            ]))
        }
        "signalingP2PNotif" => {
            let dest = fields
                .get("destinationId")
                .map(String::as_str)
                .unwrap_or("");
            let message = fields.get("message").map(String::as_str).unwrap_or("");
            let pkt = Json::obj(vec![("message", Json::str(message))]).to_string();
            if pkt.len() <= MAX_RELAY_PAYLOAD
                && let Some(target) = peer_from_user_id(dest)
                && let Some(lan) = crate::net::lan()
            {
                let _ = lan.send(target, SIG_SOCK, 0, pkt.as_bytes(), true, true, true);
            }
            None
        }
        "partyCreateRequest" => {
            let (me_uid, _) = local_identity();
            let party_id = uuid();
            let code = generate_join_code();
            if let Some(lan) = crate::net::lan() {
                let mut lobby = Lobby::new(PARTY_NS);
                lobby.id = party_id.clone();
                lobby.owner = lan.me();
                lobby.max_members = 8;
                lobby.permission = Permission::Public;
                lobby.join_by_id = true;
                lobby.attrs = vec![Attr {
                    key: "code".into(),
                    value: Value::Str(code.clone()),
                    public: true,
                }];
                lobby.members = vec![Member {
                    id: lan.me(),
                    attrs: Vec::new(),
                }];
                let _ = lan.create_lobby(lobby);
            }
            {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
                st.ws_party_id = Some(party_id.clone());
                if st.joined_parties.len() < MAX_TRACKED_LOBBIES {
                    st.joined_parties.insert(party_id.clone());
                }
            }
            let members = format!("[{me_uid}]");
            Some(encode_lobby_message(&[
                ("type", "partyCreateResponse"),
                ("id", id),
                ("code", "0"),
                ("partyId", &party_id),
                ("leaderId", &me_uid),
                ("members", &members),
                ("invitees", "[]"),
                ("invitationToken", &party_id),
                ("partyCode", &code),
            ]))
        }
        "partyInfoRequest" => {
            let pid = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws")
                .ws_party_id
                .clone();
            let Some(pid) = pid else {
                return Some(encode_lobby_message(&[
                    ("type", "partyInfoResponse"),
                    ("id", id),
                    ("code", "11233"),
                ]));
            };
            let lobby = crate::net::lan().and_then(|lan| lan.lobby(&pid));
            match lobby {
                Some(l) => {
                    let leader = peer_user_id(l.owner);
                    let members: Vec<String> =
                        l.members.iter().map(|m| peer_user_id(m.id)).collect();
                    let m_str = format!("[{}]", members.join(","));
                    Some(encode_lobby_message(&[
                        ("type", "partyInfoResponse"),
                        ("id", id),
                        ("code", "0"),
                        ("partyId", &l.id),
                        ("leaderId", &leader),
                        ("members", &m_str),
                        ("invitees", "[]"),
                        ("invitationToken", &l.id),
                    ]))
                }
                None => Some(encode_lobby_message(&[
                    ("type", "partyInfoResponse"),
                    ("id", id),
                    ("code", "11233"),
                ])),
            }
        }
        "partyLeaveRequest" => {
            let pid = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
                let taken = st.ws_party_id.take();
                if let Some(ref p) = taken {
                    st.joined_parties.remove(p);
                }
                taken
            };
            if let Some(pid) = pid
                && let Some(lan) = crate::net::lan()
            {
                let _ = lan.leave(&pid);
            }
            Some(encode_lobby_message(&[
                ("type", "partyLeaveResponse"),
                ("id", id),
                ("code", "0"),
            ]))
        }
        "partyJoinRequest" => {
            let pid = fields.get("partyId").map(String::as_str).unwrap_or("");
            if pid.is_empty() {
                return Some(encode_lobby_message(&[
                    ("type", "partyJoinResponse"),
                    ("id", id),
                    ("code", "11233"),
                ]));
            }
            let rx = register_join_waiter(pid);
            let started = crate::net::lan()
                .map(|lan| lan.join_by_id(PARTY_NS, pid).is_ok())
                .unwrap_or(false);
            if started {
                let _ = rx.recv_timeout(Duration::from_secs(2));
            }
            let lobby = crate::net::lan().and_then(|lan| lan.lobby(pid));
            match lobby {
                Some(l) => {
                    {
                        let mut st =
                            lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
                        st.ws_party_id = Some(l.id.clone());
                        if st.joined_parties.len() < MAX_TRACKED_LOBBIES {
                            st.joined_parties.insert(l.id.clone());
                        }
                    }
                    let leader = peer_user_id(l.owner);
                    let members: Vec<String> =
                        l.members.iter().map(|m| peer_user_id(m.id)).collect();
                    let m_str = format!("[{}]", members.join(","));
                    Some(encode_lobby_message(&[
                        ("type", "partyJoinResponse"),
                        ("id", id),
                        ("code", "0"),
                        ("partyId", &l.id),
                        ("leaderId", &leader),
                        ("members", &m_str),
                        ("invitees", "[]"),
                        ("invitationToken", &l.id),
                    ]))
                }
                None => Some(encode_lobby_message(&[
                    ("type", "partyJoinResponse"),
                    ("id", id),
                    ("code", "11233"),
                ])),
            }
        }
        "partySendNotifRequest" => Some(encode_lobby_message(&[
            ("type", "partySendNotifResponse"),
            ("id", id),
            ("code", "0"),
        ])),
        other => {
            if !other.is_empty() {
                crate::log::gap("accelbyte", &format!("lobby ws {other}"));
            }
            None
        }
    }
}

fn handshake_response(req: &Request) -> Option<String> {
    let key = req.header("sec-websocket-key")?;
    let accept = accept_key(key);
    let proto_hdr = req
        .header("sec-websocket-protocol")
        .and_then(|v| v.split(',').next())
        .map(str::trim)
        .filter(|p| !p.is_empty() && !p.contains(['\r', '\n']))
        .map(|p| format!("Sec-WebSocket-Protocol: {p}\r\n"))
        .unwrap_or_default();
    Some(format!(
        "HTTP/1.1 101 Switching Protocols\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Accept: {accept}\r\n\
         {proto_hdr}\r\n"
    ))
}

/// Serves an upgraded TLS WebSocket connection on `/lobby/` or `/lobby`.
pub fn serve_tls(mut tls: TlsStream, req: &Request, initial: Vec<u8>) {
    ensure_pump();

    let Some(handshake) = handshake_response(req) else {
        return;
    };
    if tls.write_all(handshake.as_bytes()).is_err() || tls.flush().is_err() {
        return;
    }

    let conn_id = next_conn_id();
    let session_id = req
        .header("x-ab-lobbysessionid")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(uuid);
    let (tx, rx) = mpsc::channel::<Out>();

    let registered = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
        if st.sockets.len() >= MAX_SOCKETS {
            false
        } else {
            st.sockets.insert(conn_id, tx);
            true
        }
    };
    if !registered {
        let _ = tls.write_all(&frame(OP_CLOSE, &1013u16.to_be_bytes()));
        return;
    }

    // AccelByte SDK expects `connectNotif` immediately after WebSocket open.
    let connect_msg =
        encode_lobby_message(&[("type", "connectNotif"), ("lobbySessionID", &session_id)]);
    if tls
        .write_all(&frame(OP_TEXT, connect_msg.as_bytes()))
        .is_err()
        || tls.flush().is_err()
    {
        cleanup_socket(conn_id);
        return;
    }

    let _ = tls.set_read_timeout(Some(POLL));
    let mut buf = initial;
    let mut frag_buf: Vec<u8> = Vec::new();
    let mut frag_op: u8 = 0;
    let mut tmp = [0u8; 4096];

    loop {
        // 1. Drain outbound notifications queued for this socket.
        loop {
            match rx.try_recv() {
                Ok(Out::Text(msg)) => {
                    if tls.write_all(&frame(OP_TEXT, msg.as_bytes())).is_err() {
                        cleanup_socket(conn_id);
                        return;
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    cleanup_socket(conn_id);
                    return;
                }
            }
        }
        let _ = tls.flush();

        // 2. Parse any buffered WebSocket frames.
        while let Some((fin, opcode, payload, consumed)) = parse_frame(&buf) {
            buf.drain(..consumed);
            match opcode {
                OP_CLOSE => {
                    let _ = tls.write_all(&frame(OP_CLOSE, &[]));
                    cleanup_socket(conn_id);
                    return;
                }
                OP_PING => {
                    if tls.write_all(&frame(OP_PONG, &payload)).is_err() || tls.flush().is_err() {
                        cleanup_socket(conn_id);
                        return;
                    }
                }
                OP_PONG => {}
                OP_TEXT | OP_BINARY | 0 => {
                    if opcode != 0 {
                        frag_buf.clear();
                        frag_op = opcode;
                    }
                    if frag_buf.len() + payload.len() > MESSAGE_MAX {
                        let _ = tls.write_all(&frame(OP_CLOSE, &1009u16.to_be_bytes()));
                        cleanup_socket(conn_id);
                        return;
                    }
                    frag_buf.extend_from_slice(&payload);
                    if fin {
                        if frag_op == OP_TEXT
                            && let Ok(text) = std::str::from_utf8(&frag_buf)
                            && let Some(reply) = handle_lobby_message(text)
                            && (tls.write_all(&frame(OP_TEXT, reply.as_bytes())).is_err()
                                || tls.flush().is_err())
                        {
                            cleanup_socket(conn_id);
                            return;
                        }
                        frag_buf.clear();
                        frag_op = 0;
                    }
                }
                _ => {}
            }
        }

        // 3. Read next chunk from TLS stream.
        match tls.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => {
                if buf.len() + n > MESSAGE_MAX * 2 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(_) => break,
        }
    }

    cleanup_socket(conn_id);
}

fn cleanup_socket(conn_id: u64) {
    lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws")
        .sockets
        .remove(&conn_id);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_encodes_lobby_text_frames() {
        let raw = "type: setSessionAttributeRequest\nid: req-1\nkey: map\nvalue: arena\n";
        let parsed = parse_lobby_message(raw);
        assert_eq!(
            parsed.get("type").map(String::as_str),
            Some("setSessionAttributeRequest")
        );
        assert_eq!(parsed.get("id").map(String::as_str), Some("req-1"));
        assert_eq!(parsed.get("key").map(String::as_str), Some("map"));
        assert_eq!(parsed.get("value").map(String::as_str), Some("arena"));

        let enc = encode_lobby_message(&[("type", "test"), ("val", "a\nb\rc")]);
        assert_eq!(enc, "type: test\nval: abc\n");
    }

    #[test]
    fn session_attribute_and_channel_requests_reply_with_code_zero() {
        let set_reply = handle_lobby_message(
            "type: setSessionAttributeRequest\nid: 42\nkey: region\nvalue: lan\n",
        )
        .unwrap();
        let p = parse_lobby_message(&set_reply);
        assert_eq!(
            p.get("type").map(String::as_str),
            Some("setSessionAttributeResponse")
        );
        assert_eq!(p.get("id").map(String::as_str), Some("42"));
        assert_eq!(p.get("code").map(String::as_str), Some("0"));

        let get_reply =
            handle_lobby_message("type: getSessionAttributeRequest\nid: 43\nkey: region\n")
                .unwrap();
        let gp = parse_lobby_message(&get_reply);
        assert_eq!(gp.get("value").map(String::as_str), Some("lan"));
    }

    #[test]
    fn waiters_clean_up_on_drop_and_deliver_early_search_results() {
        let lobby_id = "waiter-drop-test-lobby";
        {
            let _w = register_join_waiter(lobby_id);
            let st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
            assert!(st.join_waiters.contains_key(lobby_id));
        }
        {
            let st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
            assert!(!st.join_waiters.contains_key(lobby_id));
        }

        let sid = 987_654_321u64;
        {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
            let mut l = Lobby::new(GAME_SESSION_NS);
            l.id = "early-sess".into();
            st.early_searches.insert(sid, (Instant::now(), vec![l]));
        }
        let waiter = register_search_waiter(sid);
        let got = waiter.recv_timeout(Duration::from_millis(50)).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].id, "early-sess");
    }

    #[test]
    fn insert_match_ticket_prunes_matched_tickets_when_full() {
        let prefix = "prune-test-";
        for i in 0..MAX_TICKETS {
            let tid = format!("{prefix}{i}");
            assert!(insert_match_ticket(MatchTicket {
                ticket_id: tid,
                match_pool: "quick".into(),
                namespace: "ns".into(),
                lobby_id: format!("mm-{i}"),
                created_at: String::new(),
                min_players: 2,
                max_players: 4,
                attributes_json: "{}".into(),
                matched_session_id: Some(format!("sess-{i}")),
            }));
        }
        let extra = format!("{prefix}extra");
        assert!(insert_match_ticket(MatchTicket {
            ticket_id: extra.clone(),
            match_pool: "quick".into(),
            namespace: "ns".into(),
            lobby_id: "mm-extra".into(),
            created_at: String::new(),
            min_players: 2,
            max_players: 4,
            attributes_json: "{}".into(),
            matched_session_id: None,
        }));
        assert!(remove_match_ticket(&extra).is_some());
    }

    #[test]
    fn handshake_response_echoes_sec_websocket_protocol() {
        let mut req = Request {
            method: "GET".into(),
            path: "/lobby/".into(),
            headers: vec![
                (
                    "sec-websocket-key".into(),
                    "dGhlIHNhbXBsZSBub25jZQ==".into(),
                ),
                ("sec-websocket-protocol".into(), "v1.lobby, v2.lobby".into()),
            ],
            body: Vec::new(),
        };
        let resp = handshake_response(&req).unwrap();
        assert!(resp.starts_with("HTTP/1.1 101 Switching Protocols\r\n"));
        assert!(resp.contains("Sec-WebSocket-Protocol: v1.lobby\r\n"));
        assert!(resp.ends_with("\r\n\r\n"));

        req.headers.pop();
        let resp_no_proto = handshake_response(&req).unwrap();
        assert!(!resp_no_proto.contains("Sec-WebSocket-Protocol"));
        assert!(resp_no_proto.ends_with("\r\n\r\n"));
    }
}
