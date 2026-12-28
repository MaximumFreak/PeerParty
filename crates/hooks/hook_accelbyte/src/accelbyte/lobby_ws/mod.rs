//! AccelByte Lobby WebSocket (`/lobby/`), newline-delimited `key: value\n` text protocol,
//! and background LAN event/packet/matchmaking pump (`Front::AccelByte`).

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TryRecvError, TrySendError};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{
    Attr, Event, JoinResult, Lan, Lobby, Member, MemberStatus, PeerId, Permission, Query, Value,
};

use crate::https::Request;
use crate::net::Front;
use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::baas::{SearchHub, SearchWaiter};
use crate::util::encoding::{base64, random_text, uuid};
use crate::util::json::Json;
use crate::util::time::now_iso;
use crate::util::ws::{OP_BINARY, OP_CLOSE, OP_PING, OP_PONG, OP_TEXT, frame, parse_frame};

use super::auth::{active_namespace, peer_user_id};
use super::{CHAT_SOCK, GAME_SESSION_NS, MM_NS, NOTIF_SOCK, PARTY_NS, SIG_SOCK};

/// WebSocket read poll interval.
pub const POLL: Duration = Duration::from_millis(25);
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
const SOCKET_QUEUE_CAP: usize = 128;
const MAX_PENDING_JOINS: usize = 64;
const MAX_WAITERS_PER_LOBBY: usize = 16;
const MAX_PENDING_SEARCHES: usize = 128;
const MAX_TICKETS: usize = 32;
const MAX_TRACKED_LOBBIES: usize = 64;
const MAX_SESSION_ATTRS: usize = 64;
const MAX_FRIENDS: usize = 256;

const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

enum Out {
    Text(Arc<str>),
}

/// Active AccelByte Match2 ticket tracked in local lobby state.
#[derive(Clone)]
pub struct MatchTicket {
    /// Unique ticket identifier.
    pub ticket_id: String,
    /// Target matchmaking pool name.
    pub match_pool: String,
    /// AccelByte namespace owning the ticket.
    pub namespace: String,
    /// Backing PeerParty lobby ID.
    pub lobby_id: String,
    /// Creation timestamp formatted as RFC 3339.
    pub created_at: String,
    /// Minimum player count required to match.
    pub min_players: usize,
    /// Maximum player count allowed in the match.
    pub max_players: usize,
    /// Raw JSON string of ticket attributes.
    pub attributes_json: String,
    /// Matched session ID once matchmaking completes, if any.
    pub matched_session_id: Option<String>,
}

#[derive(Default)]
struct LobbyState {
    sockets: HashMap<u64, SyncSender<Out>>,
    /// One-shot waiters for HTTP `POST .../join` waiting on `Event::JoinDone`.
    join_waiters: HashMap<String, VecDeque<(u64, Sender<JoinResult>)>>,
    /// FIFO insertion order for `join_waiters` keys.
    join_waiter_order: VecDeque<String>,
    /// Search IDs initiated by the background matchmaker pump.
    mm_searches: HashSet<u64>,
    /// Active Match2 tickets keyed by `ticket_id`.
    tickets: HashMap<String, MatchTicket>,
    /// Matched `MM_NS` lobbies scheduled to be left after `MM_LEAVE_GRACE`.
    pending_mm_leaves: Vec<(Instant, String)>,
    /// Earliest due `Instant` across `pending_mm_leaves`, or `None` when empty.
    next_leave: Option<Instant>,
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

impl LobbyState {
    fn schedule_mm_leave(&mut self, due_at: Instant, lobby_id: String) {
        self.pending_mm_leaves.push((due_at, lobby_id));
        self.next_leave = Some(match self.next_leave {
            Some(prev) => prev.min(due_at),
            None => due_at,
        });
    }

    fn take_due_mm_leaves(&mut self, now: Instant) -> Vec<String> {
        let Some(next) = self.next_leave else {
            return Vec::new();
        };
        if now < next {
            return Vec::new();
        }
        let mut due = Vec::new();
        let mut earliest: Option<Instant> = None;
        self.pending_mm_leaves.retain(|(at, lid)| {
            if *at <= now {
                due.push(lid.clone());
                false
            } else {
                earliest = Some(match earliest {
                    Some(prev) => prev.min(*at),
                    None => *at,
                });
                true
            }
        });
        self.next_leave = earliest;
        due
    }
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

fn searches() -> &'static SearchHub {
    static HUB: OnceLock<SearchHub> = OnceLock::new();
    HUB.get_or_init(|| SearchHub::new("accelbyte.lobby_ws.search"))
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
    const MAX_LOBBY_FIELDS: usize = 256;
    let mut map = HashMap::new();
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim();
            if map.len() >= MAX_LOBBY_FIELDS && !map.contains_key(key) {
                break;
            }
            map.insert(key.to_string(), v.trim().to_string());
        }
    }
    map
}

/// Encodes `(key, value)` pairs into AccelByte's `key: value\n` wire format.
pub fn encode_lobby_message(fields: &[(&str, &str)]) -> String {
    let cap = fields.iter().map(|(k, v)| k.len() + v.len() + 3).sum();
    let mut out = String::with_capacity(cap);
    for (k, v) in fields {
        if k.as_bytes().iter().any(|&b| b == b'\r' || b == b'\n') {
            for c in k.chars() {
                if c != '\r' && c != '\n' {
                    out.push(c);
                }
            }
        } else {
            out.push_str(k);
        }
        out.push_str(": ");
        if v.as_bytes().iter().any(|&b| b == b'\r' || b == b'\n') {
            for c in v.chars() {
                if c != '\r' && c != '\n' {
                    out.push(c);
                }
            }
        } else {
            out.push_str(v);
        }
        out.push('\n');
    }
    out
}

fn broadcast_to_sockets(txs: &[(u64, SyncSender<Out>)], msg: String) -> Vec<u64> {
    if txs.is_empty() {
        return Vec::new();
    }
    let msg: Arc<str> = Arc::from(msg);
    let mut dead = Vec::new();
    for (id, tx) in txs {
        match tx.try_send(Out::Text(Arc::clone(&msg))) {
            Ok(()) | Err(TrySendError::Full(_)) => {}
            Err(TrySendError::Disconnected(_)) => dead.push(*id),
        }
    }
    dead
}

/// Broadcasts a raw AccelByte Lobby text message to all connected WebSockets.
pub fn broadcast_raw(msg: String) {
    let txs: Vec<(u64, SyncSender<Out>)> = {
        let st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
        st.sockets
            .iter()
            .map(|(&id, tx)| (id, tx.clone()))
            .collect()
    };
    let dead = broadcast_to_sockets(&txs, msg);
    if !dead.is_empty() {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
        for id in dead {
            st.sockets.remove(&id);
        }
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
    /// Waits up to `timeout` for the matching `Event::JoinDone` result.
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
                st.join_waiter_order.retain(|k| k != &self.lobby_id);
            }
        }
    }
}

/// Registers a bounded one-shot waiter for `Event::JoinDone` on `lobby_id`.
pub fn register_join_waiter(lobby_id: &str) -> JoinWaiter {
    let token = next_conn_id();
    let (tx, rx) = mpsc::channel();
    let mut st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
    let list = if let Some(list) = st.join_waiters.get_mut(lobby_id) {
        list
    } else {
        while st.join_waiters.len() >= MAX_PENDING_JOINS {
            let Some(oldest) = st.join_waiter_order.pop_front() else {
                break;
            };
            st.join_waiters.remove(&oldest);
        }
        st.join_waiter_order.push_back(lobby_id.to_string());
        st.join_waiters.entry(lobby_id.to_string()).or_default()
    };
    if list.len() >= MAX_WAITERS_PER_LOBBY {
        list.pop_front();
    }
    list.push_back((token, tx));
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
    searches().register(search_id)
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
                st.take_due_mm_leaves(Instant::now())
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
        crate::net::wait_events(Front::AccelByte, PUMP_POLL);
    }
}

fn party_member_notif_kind(status: MemberStatus) -> Option<&'static str> {
    match status {
        MemberStatus::Joined => Some("partyJoinNotif"),
        MemberStatus::Left | MemberStatus::Disconnected | MemberStatus::Kicked => {
            Some("partyLeaveNotif")
        }
        MemberStatus::Closed | MemberStatus::Promoted => None,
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
                st.join_waiter_order.retain(|k| k != &lobby);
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
            let is_mm = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws");
                st.mm_searches.remove(&search)
            };
            if is_mm {
                try_complete_matchmaking(lan, &results);
            } else {
                searches().complete(search, results);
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
            if is_ws_party && let Some(kind) = party_member_notif_kind(status) {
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
        let cap = ticket.max_players.max(2);
        if peers.len() > cap {
            peers.select_nth_unstable_by_key(cap - 1, |(p, _)| p.0);
            peers.truncate(cap);
        }
        peers.sort_by_key(|(p, _)| p.0);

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
            if let Err(err) = lan.create_lobby(lobby) {
                crate::log!("accelbyte lobby_ws: mm create_lobby({session_id}) failed: {err:?}");
                continue;
            }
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
                st.schedule_mm_leave(Instant::now() + MM_LEAVE_GRACE, lid);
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

fn bind_notif_sender(payload: &Json, from_uid: &str) -> Option<Json> {
    let Json::Obj(mut fields) = payload.clone() else {
        return None;
    };
    fields.retain(|(k, _)| k != "SenderID" && k != "senderId");
    fields.push(("SenderID".to_string(), Json::str(from_uid)));
    Some(Json::Obj(fields))
}

fn handle_lan_packet(peer: PeerId, sock: &str, data: &[u8]) {
    if data.len() > MAX_RELAY_PAYLOAD {
        return;
    }
    let Some(lan) = crate::net::lan_if_started() else {
        return;
    };
    if !lan.peers().iter().any(|(p, _)| *p == peer) {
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
                    let party_id = lock_ordered(state(), LockLevel::SdkState, "accelbyte.lobby_ws")
                        .ws_party_id
                        .clone();
                    let in_party = party_id
                        .as_deref()
                        .and_then(|pid| lan.lobby(pid))
                        .is_some_and(|l| l.member(peer).is_some());
                    if !in_party {
                        return;
                    }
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
            if !matches!(topic, "OnSessionInvited" | "OnPartyInvited") {
                return;
            }
            let Some(bound) = bind_notif_sender(json.get("payload"), &from_uid) else {
                return;
            };
            push_message_notif(topic, &bound);
        }
        _ => {}
    }
}

/// Serves an upgraded WebSocket stream on `/lobby/` or `/lobby`.
pub fn serve_stream<S: Read + Write>(mut tls: S, req: &Request, initial: Vec<u8>) {
    ensure_pump();

    let Some(handshake) = crate::util::ws::handshake_response(req, true) else {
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
    let (tx, rx) = mpsc::sync_channel::<Out>(SOCKET_QUEUE_CAP);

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
                    if payload.len() > 125 {
                        let _ = tls.write_all(&frame(OP_CLOSE, &1002u16.to_be_bytes()));
                        cleanup_socket(conn_id);
                        return;
                    }
                    if tls.write_all(&frame(OP_PONG, &payload)).is_err() || tls.flush().is_err() {
                        cleanup_socket(conn_id);
                        return;
                    }
                }
                OP_PONG => {}
                OP_TEXT | OP_BINARY | 0 => {
                    if (opcode == 0 && frag_op == 0) || (opcode != 0 && frag_op != 0) {
                        let _ = tls.write_all(&frame(OP_CLOSE, &1002u16.to_be_bytes()));
                        cleanup_socket(conn_id);
                        return;
                    }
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

mod handlers;
pub(crate) use handlers::handle_lobby_message;

#[cfg(test)]
mod tests;
