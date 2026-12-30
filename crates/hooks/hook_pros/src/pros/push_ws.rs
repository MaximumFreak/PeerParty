//! PROS / Hydra 5 Push WebSocket (`wss://push.prismray.io/...`) and background
//! `Front::Pros` LAN event/packet pump.
//!
//! The Hydra Push protocol runs binary Protobuf frames over TLS WebSocket:
//! 1. Client connects and sends `PushAuthorizationData` / `PushClientData`.
//! 2. Server replies with `PushToken` (`1: instance_key; 3: user_key`) followed by
//!    a `PushMessageHeader(CONFIGURATION = 9)` + `PushConfigurationMessage` frame.
//! 3. Client sends `PushClientMessage` frames (`SIGNALING = 1`, `HEARTBEAT = 2`,
//!    `SET_KEY_VALUES = 3`). Server answers `HEARTBEAT` with `SERVER_PONG = 12` and
//!    relays `SignalingMessage` packets across PeerParty's LAN P2P channel (`SIG_SOCK`).
//! 4. Server pushes `PresencePartyUpdate`, `PresenceSessionUpdate`, `PresenceUserUpdate`,
//!    `FriendsUpdate`, and `MessagingUserUpdate` frames as LAN lobbies/peers change.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use peerparty_core::JoinResult;
use peerparty_core::sync::traced::Mutex;

use crate::https::Request;
use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::baas::{SearchHub, SearchWaiter};
use crate::util::encoding::random_text;
use crate::util::http::write_http_error;
use crate::util::ws::{FrameAction, OP_BINARY, OP_TEXT, frame, handshake_response, serve_frames};

use super::auth::{local_identity, peer_from_user_id};
use super::pb::{PbReader, PbWriter, WIRE_LEN, WIRE_VARINT, encode_duration};
use super::{CHAT_SOCK, INVITE_SOCK, PARTY_NS, SESSION_NS, SIG_SOCK};

#[path = "push_ws_pump.rs"]
mod pump;
pub use pump::ensure_pump;

/// WebSocket read poll interval.
const POLL: Duration = Duration::from_millis(25);
/// Maximum assembled WebSocket message size (1 MiB).
const MESSAGE_MAX: usize = 1 << 20;
/// Maximum payload bytes relayed over LAN P2P channels.
const MAX_RELAY_PAYLOAD: usize = 64 * 1024;
/// Bounds for internal state tables.
const MAX_SOCKETS: usize = 32;
const OUT_QUEUE_CAP: usize = 256;
const MAX_PENDING_JOINS: usize = 64;
const MAX_WAITERS_PER_LOBBY: usize = 16;
const MAX_TRACKED_LOBBIES: usize = 64;

/// Push message type for user presence updates.
pub const PUSH_MSG_PRESENCE_USER_UPDATE: i32 = 1;
/// Push message type for party presence updates.
pub const PUSH_MSG_PRESENCE_PARTY_UPDATE: i32 = 2;
/// Push message type for session presence updates.
pub const PUSH_MSG_PRESENCE_SESSION_UPDATE: i32 = 3;
/// Push message type for relayed P2P signaling payloads.
pub const PUSH_MSG_SIGNALING: i32 = 5;
/// Push message type for async messaging updates.
pub const PUSH_MSG_MESSAGING_USER_UPDATE: i32 = 6;
/// Push message type for initial server configuration.
pub const PUSH_MSG_CONFIGURATION: i32 = 9;
/// Push message type for heartbeat pong replies.
pub const PUSH_MSG_SERVER_PONG: i32 = 12;

/// `PushClientMessageType` enum values from Hydra Push proto.
const CLIENT_MSG_SIGNALING: i32 = 1;
const CLIENT_MSG_HEARTBEAT: i32 = 2;
const CLIENT_MSG_SET_KEY_VALUES: i32 = 3;

const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

/// Outgoing WebSocket binary frames queued for one socket. Multi-frame Hydra Push
/// messages (`PushMessageHeader` + payload, or handshake `PushToken` + config) are
/// sent together in `Batch` so concurrent broadcasters can never interleave frames.
enum Out {
    Single(Arc<[u8]>),
    Batch(Vec<Arc<[u8]>>),
}

#[derive(Default)]
struct PushState {
    sockets: HashMap<u64, SyncSender<Out>>,
    join_waiters: HashMap<String, VecDeque<(u64, Sender<JoinResult>)>>,
    join_waiter_order: VecDeque<String>,
    joined_sessions: HashSet<String>,
    joined_sessions_order: VecDeque<String>,
    joined_parties: HashSet<String>,
    joined_parties_order: VecDeque<String>,
    user_static_data: String,
    user_dynamic_data: String,
    key_values: HashMap<String, String>,
}

fn state() -> &'static Mutex<PushState> {
    static STATE: OnceLock<Mutex<PushState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("pros.push_ws", PushState::default()))
}

fn searches() -> &'static SearchHub {
    static HUB: OnceLock<SearchHub> = OnceLock::new();
    HUB.get_or_init(|| SearchHub::new("pros.push_ws.search"))
}

fn next_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Generates a random 6-character uppercase join code for PROS parties and sessions.
pub fn generate_join_code() -> String {
    random_text(6, CODE_ALPHABET)
}

/// Encodes `PushToken` (`1: int32 instance_key; 3: string user_key`).
pub fn encode_push_token(instance_key: i32, user_key: &str) -> Vec<u8> {
    let mut w = PbWriter::new();
    w.write_i32(1, instance_key);
    w.write_string(3, user_key);
    w.into_bytes()
}

/// Encodes `PushMessageHeader` (`1: PushToken; 2: PushMessageType; 3: int32 version`).
pub fn encode_push_header(token: &[u8], msg_type: i32, version: i32) -> Vec<u8> {
    let mut w = PbWriter::new();
    w.write_message_always(1, token);
    w.write_i32(2, msg_type);
    w.write_i32(3, version);
    w.into_bytes()
}

/// Encodes `PushConfigurationMessage` (`1: Duration heartbeat_interval`).
pub fn encode_push_config(heartbeat_secs: i64) -> Vec<u8> {
    let mut w = PbWriter::new();
    w.write_message_always(1, &encode_duration(heartbeat_secs));
    w.into_bytes()
}

#[cfg(test)]
fn broadcast_to_sockets(txs: &[SyncSender<Out>], msg_type: i32, payload: Option<&[u8]>) {
    if txs.is_empty() {
        return;
    }
    let (uid, _) = local_identity();
    let token = encode_push_token(1, &uid);
    let header: Arc<[u8]> = Arc::from(encode_push_header(&token, msg_type, 1));
    let body: Option<Arc<[u8]>> = payload.map(Arc::from);
    for tx in txs {
        let msg = match &body {
            Some(body) => Out::Batch(vec![Arc::clone(&header), Arc::clone(body)]),
            None => Out::Single(Arc::clone(&header)),
        };
        let _ = tx.try_send(msg);
    }
}

/// Broadcasts a two-part Hydra Push server notification (`header` frame followed by
/// optional `payload` frame) to all connected Push WebSocket clients.
pub fn broadcast_push(msg_type: i32, payload: Option<&[u8]>) {
    if lock_ordered(state(), LockLevel::SdkState, "pros.push_ws")
        .sockets
        .is_empty()
    {
        return;
    }
    let (uid, _) = local_identity();
    let token = encode_push_token(1, &uid);
    let header: Arc<[u8]> = Arc::from(encode_push_header(&token, msg_type, 1));
    let body: Option<Arc<[u8]>> = payload.map(Arc::from);
    let st = lock_ordered(state(), LockLevel::SdkState, "pros.push_ws");
    for tx in st.sockets.values() {
        let msg = match &body {
            Some(body) => Out::Batch(vec![Arc::clone(&header), Arc::clone(body)]),
            None => Out::Single(Arc::clone(&header)),
        };
        let _ = tx.try_send(msg);
    }
}

/// RAII guard for a pending `Event::JoinDone` waiter; removes the waiter on drop.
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
        let mut st = lock_ordered(state(), LockLevel::SdkState, "pros.push_ws");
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
    let token = next_id();
    let (tx, rx) = mpsc::channel();
    let mut st = lock_ordered(state(), LockLevel::SdkState, "pros.push_ws");
    let list = if let Some(list) = st.join_waiters.get_mut(lobby_id) {
        list
    } else {
        while st.join_waiters.len() >= MAX_PENDING_JOINS {
            let Some(oldest) = st.join_waiter_order.pop_front() else {
                break;
            };
            st.join_waiters.remove(&oldest);
        }
        let key = lobby_id.to_string();
        st.join_waiter_order.push_back(key.clone());
        st.join_waiters.entry(key).or_default()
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
pub fn register_search_waiter(search_id: u64) -> SearchWaiter {
    searches().register(search_id)
}

fn note_joined(set: &mut HashSet<String>, order: &mut VecDeque<String>, id: &str) {
    if set.contains(id) {
        return;
    }
    while set.len() >= MAX_TRACKED_LOBBIES {
        let Some(oldest) = order.pop_front() else {
            break;
        };
        set.remove(&oldest);
    }
    let key = id.to_string();
    set.insert(key.clone());
    order.push_back(key);
}

fn note_left(set: &mut HashSet<String>, order: &mut VecDeque<String>, id: &str) {
    if set.remove(id) {
        order.retain(|k| k != id);
    }
}

/// Records a joined PROS game session ID (bounded to `MAX_TRACKED_LOBBIES`).
pub fn note_joined_session(id: &str) {
    let mut st = lock_ordered(state(), LockLevel::SdkState, "pros.push_ws");
    let st = &mut *st;
    note_joined(&mut st.joined_sessions, &mut st.joined_sessions_order, id);
}

/// Removes a left PROS game session ID from the tracked set.
pub fn note_left_session(id: &str) {
    let mut st = lock_ordered(state(), LockLevel::SdkState, "pros.push_ws");
    let st = &mut *st;
    note_left(&mut st.joined_sessions, &mut st.joined_sessions_order, id);
}

/// Returns a snapshot of currently tracked PROS game session IDs.
pub fn joined_sessions() -> Vec<String> {
    lock_ordered(state(), LockLevel::SdkState, "pros.push_ws")
        .joined_sessions
        .iter()
        .cloned()
        .collect()
}

/// Records a joined PROS party ID (bounded to `MAX_TRACKED_LOBBIES`).
pub fn note_joined_party(id: &str) {
    let mut st = lock_ordered(state(), LockLevel::SdkState, "pros.push_ws");
    let st = &mut *st;
    note_joined(&mut st.joined_parties, &mut st.joined_parties_order, id);
}

/// Removes a left PROS party ID from the tracked set.
pub fn note_left_party(id: &str) {
    let mut st = lock_ordered(state(), LockLevel::SdkState, "pros.push_ws");
    let st = &mut *st;
    note_left(&mut st.joined_parties, &mut st.joined_parties_order, id);
}

/// Returns a snapshot of currently tracked PROS party IDs.
pub fn joined_parties() -> Vec<String> {
    lock_ordered(state(), LockLevel::SdkState, "pros.push_ws")
        .joined_parties
        .iter()
        .cloned()
        .collect()
}

/// Maximum bytes retained for cached static or dynamic user presence data.
const MAX_USER_DATA_BYTES: usize = 4096;

pub(super) fn cap_utf8(mut s: String, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s.truncate(end);
    s
}

/// Updates the cached static user presence data for the local player.
pub fn set_local_static_data(data: String) {
    lock_ordered(state(), LockLevel::SdkState, "pros.push_ws").user_static_data =
        cap_utf8(data, MAX_USER_DATA_BYTES);
}

/// Updates the cached dynamic user presence data for the local player.
pub fn set_local_dynamic_data(data: String) {
    lock_ordered(state(), LockLevel::SdkState, "pros.push_ws").user_dynamic_data =
        cap_utf8(data, MAX_USER_DATA_BYTES);
}

/// Returns `(static_data, dynamic_data)` cached for the local player.
pub fn local_user_data() -> (String, String) {
    let st = lock_ordered(state(), LockLevel::SdkState, "pros.push_ws");
    (st.user_static_data.clone(), st.user_dynamic_data.clone())
}

/// Parsed `SignalingMessage` target user ID for LAN P2P routing.
fn signaling_target_user_id(raw: &[u8]) -> Option<String> {
    let mut r = PbReader::new(raw);
    while let Some((f, wire)) = r.next_tag() {
        if f == 4 && wire == WIRE_LEN {
            return r.read_string();
        }
        r.skip(wire)?;
    }
    None
}

/// Rewrites `user_id_from` (field 3) on a `SignalingMessage` to `sender_uid` so a
/// sender can never omit or spoof the originating PROS user ID.
///
/// Returns `None` if the protobuf payload is malformed or contains an unsupported wire
/// type, preventing unparsed trailing bytes from smuggling a spoofed field 3.
fn ensure_signaling_sender(raw: &[u8], sender_uid: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(raw.len() + sender_uid.len() + 4);
    let mut r = PbReader::new(raw);
    while !r.is_eof() {
        let start = r.pos();
        let (f, wire) = r.next_tag()?;
        r.skip(wire)?;
        if f != 3 {
            out.extend_from_slice(raw.get(start..r.pos())?);
        }
    }
    if !sender_uid.is_empty() {
        // Protobuf field 3 (`user_id_from`): tag (3 << 3) | WIRE_LEN (2) = 0x1a.
        out.push(0x1a);
        let mut n = sender_uid.len();
        while n >= 0x80 {
            out.push(((n as u8) & 0x7f) | 0x80);
            n >>= 7;
        }
        out.push(n as u8);
        out.extend_from_slice(sender_uid.as_bytes());
    }
    Some(out)
}

fn handle_client_binary(payload: &[u8], tx: &SyncSender<Out>, authed: &mut bool) {
    let (uid, _) = local_identity();
    if !*authed {
        // First binary frame on a Hydra Push WebSocket is `PushAuthorizationData` or
        // `PushClientData`. Reply with `PushToken` + `PushConfigurationMessage`.
        *authed = true;
        let token = encode_push_token(1, &uid);
        let header = encode_push_header(&token, PUSH_MSG_CONFIGURATION, 1);
        let cfg = encode_push_config(15);
        let _ = tx.try_send(Out::Batch(vec![
            Arc::from(token),
            Arc::from(header),
            Arc::from(cfg),
        ]));
        return;
    }

    // Subsequent binary frames are `PushClientMessage`:
    // 1: PushClientMessageType (SIGNALING=1, HEARTBEAT=2, SET_KEY_VALUES=3)
    // 2: SignalingMessage signal
    // 3: PushHeartbeatMessage heartbeat
    // 4: PushSetKeyValues key_values
    let mut msg_type = 0i32;
    let mut signal_bytes: Option<&[u8]> = None;
    let mut r = PbReader::new(payload);
    while let Some((f, wire)) = r.next_tag() {
        match (f, wire) {
            (1, WIRE_VARINT) => {
                if let Some(t) = r.read_i32() {
                    msg_type = t;
                }
            }
            (2, WIRE_LEN) => {
                signal_bytes = r.read_bytes();
            }
            _ => {
                if r.skip(wire).is_none() {
                    break;
                }
            }
        }
    }

    match msg_type {
        CLIENT_MSG_HEARTBEAT => {
            let token = encode_push_token(1, &uid);
            let header = encode_push_header(&token, PUSH_MSG_SERVER_PONG, 1);
            let _ = tx.try_send(Out::Single(Arc::from(header)));
        }
        CLIENT_MSG_SIGNALING => {
            if let Some(sig) = signal_bytes
                && sig.len() <= MAX_RELAY_PAYLOAD
                && let Some(target_uid) = signaling_target_user_id(sig)
                && let Some(patched) = ensure_signaling_sender(sig, &uid)
                && patched.len() <= MAX_RELAY_PAYLOAD
            {
                if target_uid == uid {
                    let token = encode_push_token(1, &uid);
                    let header = encode_push_header(&token, PUSH_MSG_SIGNALING, 1);
                    let _ = tx.try_send(Out::Batch(vec![Arc::from(header), Arc::from(patched)]));
                } else if let Some(target_peer) = peer_from_user_id(&target_uid)
                    && let Some(lan) = crate::net::lan()
                {
                    let _ = lan.send(
                        target_peer,
                        SIG_SOCK,
                        0,
                        &patched,
                        peerparty_core::SendOpts::RELIABLE,
                    );
                }
            }
        }
        CLIENT_MSG_SET_KEY_VALUES => {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "pros.push_ws");
            if st.key_values.len() < 64 {
                st.key_values
                    .insert("last_update".to_string(), payload.len().to_string());
            }
        }
        _ => {}
    }
}

fn write_out<S: Write>(stream: &mut S, msg: Out) -> bool {
    match msg {
        Out::Single(bytes) => {
            stream.write_all(&frame(OP_BINARY, &bytes)).is_ok() && stream.flush().is_ok()
        }
        Out::Batch(frames) => {
            for bytes in frames {
                if stream.write_all(&frame(OP_BINARY, &bytes)).is_err() {
                    return false;
                }
            }
            stream.flush().is_ok()
        }
    }
}

/// Serves an upgraded WebSocket connection for PROS / Hydra Push.
pub fn serve_stream<S: Read + Write>(
    mut stream: S,
    req: &Request,
    initial: Vec<u8>,
    set_timeout: impl Fn(&S, Option<Duration>),
) {
    ensure_pump();

    let Some(handshake) = handshake_response(req, false) else {
        write_http_error(&mut stream, "400 Bad Request", r#"{"error":"bad request"}"#);
        return;
    };

    let conn_id = next_id();
    let (tx, rx) = mpsc::sync_channel::<Out>(OUT_QUEUE_CAP);

    let registered = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "pros.push_ws");
        if st.sockets.len() >= MAX_SOCKETS {
            false
        } else {
            st.sockets.insert(conn_id, tx.clone());
            true
        }
    };
    if !registered {
        write_http_error(
            &mut stream,
            "503 Service Unavailable",
            r#"{"error":"too many websocket connections"}"#,
        );
        return;
    }

    if stream.write_all(handshake.as_bytes()).is_err() || stream.flush().is_err() {
        lock_ordered(state(), LockLevel::SdkState, "pros.push_ws")
            .sockets
            .remove(&conn_id);
        return;
    }
    crate::log!("pros push websocket connected id={conn_id}");

    set_timeout(&stream, Some(POLL));

    let mut authed = false;
    serve_frames(
        &mut stream,
        initial,
        &rx,
        MESSAGE_MAX,
        write_out,
        |_s, op, payload| {
            if op == OP_BINARY || op == OP_TEXT {
                handle_client_binary(payload, &tx, &mut authed);
            }
            FrameAction::Continue
        },
    );

    lock_ordered(state(), LockLevel::SdkState, "pros.push_ws")
        .sockets
        .remove(&conn_id);
}

#[cfg(test)]
#[path = "push_ws_tests.rs"]
mod tests;
