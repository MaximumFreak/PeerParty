//! Pragma Engine WebSocket JSON-RPC gateway (`GET /v1/ws`, `GET /v1/rpc`, or any WS
//! upgrade on a Pragma host) and background `Front::Pragma` LAN event/packet pump.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Event, Lan, Lobby};

use crate::https::Request;
use crate::net::Front;
use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::json::Json;
use crate::util::ws::{
    OP_BINARY, OP_CLOSE, OP_PING, OP_PONG, OP_TEXT, accept_key, frame, parse_frame,
};

use super::auth::{
    extract_rpc_envelope, is_refused_http_path, rpc_error, rpc_notification, social_id_of,
};
use super::{INVITE_SOCK, multiplayer, social};

const POLL: Duration = Duration::from_millis(25);
const PUMP_POLL: Duration = Duration::from_millis(20);
/// Maximum accepted WebSocket text frame payload size in bytes.
pub const MESSAGE_MAX: usize = 1 << 20;
const MAX_SOCKETS: usize = 32;
const MAX_PENDING_SEARCHES: usize = 128;
const MAX_EARLY_SEARCHES: usize = 32;
const EARLY_SEARCH_TTL: Duration = Duration::from_secs(5);

#[derive(Default)]
struct WsState {
    sockets: HashMap<u64, Sender<Arc<str>>>,
    search_waiters: HashMap<u64, Sender<Vec<Lobby>>>,
    early_searches: HashMap<u64, (Instant, Vec<Lobby>)>,
}

fn state() -> &'static Mutex<WsState> {
    static STATE: OnceLock<Mutex<WsState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("pragma.ws", WsState::default()))
}

fn next_conn_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Extracts an optional bearer token from `Authorization: Bearer <token>` or `?token=`.
pub fn extract_ws_token(req: &Request) -> Option<String> {
    if let Some(auth) = req.header("authorization")
        && let Some(rest) = auth
            .trim()
            .strip_prefix("Bearer ")
            .or_else(|| auth.trim().strip_prefix("bearer "))
        && !rest.trim().is_empty()
    {
        return Some(rest.trim().to_string());
    }
    if let Some((_, query)) = req.path.split_once('?') {
        for pair in query.split('&') {
            if let Some((k, v)) = pair.split_once('=')
                && k.eq_ignore_ascii_case("token")
                && !v.trim().is_empty()
            {
                return Some(v.trim().to_string());
            }
        }
    }
    None
}

/// Broadcasts a Pragma JSON-RPC notification to all connected local WebSocket clients.
pub fn broadcast_notification(notif_type: &str, payload: Json) {
    let txs: Vec<Sender<Arc<str>>> = {
        let st = lock_ordered(state(), LockLevel::SdkState, "pragma.ws");
        st.sockets.values().cloned().collect()
    };
    if txs.is_empty() {
        return;
    }
    let text: Arc<str> = Arc::from(rpc_notification(notif_type, payload));
    for tx in txs {
        let _ = tx.send(Arc::clone(&text));
    }
}

/// RAII guard for a pending `Event::SearchDone` waiter; removes the waiter on drop.
pub struct SearchWaiter {
    search_id: u64,
    rx: Receiver<Vec<Lobby>>,
}

impl SearchWaiter {
    /// Waits up to `timeout` for the matching `Event::SearchDone` results.
    pub fn recv_timeout(&self, timeout: Duration) -> Result<Vec<Lobby>, mpsc::RecvTimeoutError> {
        self.rx.recv_timeout(timeout)
    }
}

impl Drop for SearchWaiter {
    fn drop(&mut self) {
        lock_ordered(state(), LockLevel::SdkState, "pragma.ws")
            .search_waiters
            .remove(&self.search_id);
    }
}

/// Registers a bounded one-shot waiter for `Event::SearchDone` on `search_id`.
pub fn register_search_waiter(search_id: u64) -> SearchWaiter {
    let (tx, rx) = mpsc::channel();
    let early = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.ws");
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

/// Starts the background `Front::Pragma` LAN event/packet pump once.
pub fn ensure_pump() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        if let Err(err) = std::thread::Builder::new()
            .name("pragma-lan-pump".into())
            .spawn(pump_loop)
        {
            crate::log!("pragma: failed to spawn pragma-lan-pump thread: {err}");
        }
    });
}

fn pump_loop() {
    crate::net::subscribe(Front::Pragma);
    loop {
        let mut had_work = false;
        if let Some(lan) = crate::net::lan_if_started() {
            for ev in crate::net::take(Front::Pragma) {
                had_work = true;
                handle_lan_event(lan, ev);
            }
            while let Some(pkt) = lan.receive_where(None, |s| s == INVITE_SOCK) {
                had_work = true;
                multiplayer::on_lan_party_invite(&pkt.data);
            }
        }
        if !had_work {
            crate::net::wait_events(Front::Pragma, PUMP_POLL);
        }
    }
}

fn handle_lan_event(lan: &Lan, ev: Event) {
    match ev {
        Event::ChanRequest { peer, socket } => {
            if socket == INVITE_SOCK {
                lan.accept(peer, &socket);
            }
        }
        Event::SearchDone { search, results } => {
            let waiter = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.ws");
                if let Some(tx) = st.search_waiters.remove(&search) {
                    Some(tx)
                } else {
                    let now = Instant::now();
                    st.early_searches
                        .retain(|_, (ts, _)| now.duration_since(*ts) < EARLY_SEARCH_TTL);
                    if st.early_searches.len() < MAX_EARLY_SEARCHES {
                        st.early_searches.insert(search, (now, results.clone()));
                    }
                    None
                }
            };
            if let Some(tx) = waiter {
                let _ = tx.send(results);
            }
        }
        Event::PeerJoined(peer_id) | Event::PresenceChanged(peer_id) => {
            social::on_lan_peer_presence(social_id_of(peer_id), true);
        }
        Event::PeerLeft(peer_id) => {
            social::on_lan_peer_presence(social_id_of(peer_id), false);
        }
        Event::LobbyUpdated { lobby: lobby_id } => {
            if let Some(lobby) = lan.lobby(&lobby_id) {
                multiplayer::on_lan_lobby_updated(&lobby);
            }
        }
        _ => {}
    }
}

/// Parses and dispatches a single Pragma JSON-RPC WebSocket text frame.
pub fn handle_ws_text_frame(text: &str, host: &str) -> String {
    if text.len() > MESSAGE_MAX {
        return rpc_error(
            0,
            "ERROR_PAYLOAD_TOO_LARGE",
            "websocket frame exceeds limit",
        );
    }
    let Some(envelope) = Json::parse(text) else {
        return rpc_error(0, "ERROR_INVALID_REQUEST", "malformed json-rpc frame");
    };
    let (request_id, rpc_type_opt, payload) = extract_rpc_envelope(&envelope);
    let Some(rpc_type) = rpc_type_opt else {
        return rpc_error(
            request_id,
            "ERROR_INVALID_REQUEST",
            "missing rpc type field",
        );
    };
    let (_, resp) = super::dispatch_rpc(request_id, rpc_type, payload, host);
    resp
}

fn drain_outgoing<S: Write>(stream: &mut S, rx: &Receiver<Arc<str>>) -> bool {
    loop {
        match rx.try_recv() {
            Ok(text) => {
                if stream.write_all(&frame(OP_TEXT, text.as_bytes())).is_err()
                    || stream.flush().is_err()
                {
                    return false;
                }
            }
            Err(TryRecvError::Empty) => return true,
            Err(TryRecvError::Disconnected) => return false,
        }
    }
}

/// Upgrades and serves a Pragma JSON-RPC WebSocket stream.
pub fn serve_stream<S: Read + Write>(
    mut stream: S,
    req: &Request,
    initial: Vec<u8>,
    set_timeout: impl Fn(&S, Option<Duration>),
) {
    ensure_pump();

    if is_refused_http_path(&req.path) {
        let _ = stream.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n");
        let _ = stream.flush();
        return;
    }

    let Some(ws_key) = req.header("sec-websocket-key") else {
        let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n");
        let _ = stream.flush();
        return;
    };
    let _token = extract_ws_token(req);
    let host = req.header("host").unwrap_or("api.pragma.gg").to_string();

    let accept = accept_key(ws_key);
    let handshake = format!(
        "HTTP/1.1 101 Switching Protocols\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Accept: {accept}\r\n\r\n"
    );
    if stream.write_all(handshake.as_bytes()).is_err() || stream.flush().is_err() {
        return;
    }

    let conn_id = next_conn_id();
    let (tx, rx) = mpsc::channel::<Arc<str>>();

    let registered = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.ws");
        if st.sockets.len() >= MAX_SOCKETS {
            false
        } else {
            st.sockets.insert(conn_id, tx.clone());
            true
        }
    };
    if !registered {
        let _ = stream.write_all(&frame(OP_CLOSE, &1013u16.to_be_bytes()));
        let _ = stream.flush();
        return;
    }

    set_timeout(&stream, Some(POLL));

    let mut read_buf = initial;
    let mut frag_op: u8 = 0;
    let mut frag_buf: Vec<u8> = Vec::new();
    let mut tmp = [0u8; 4096];

    'conn: loop {
        if !drain_outgoing(&mut stream, &rx) {
            break 'conn;
        }

        while let Some((fin, op, payload, consumed)) = parse_frame(&read_buf) {
            read_buf.drain(..consumed);

            if op == OP_PING {
                if stream.write_all(&frame(OP_PONG, &payload)).is_err() || stream.flush().is_err() {
                    break 'conn;
                }
                continue;
            }
            if op == OP_PONG {
                continue;
            }
            if op == OP_CLOSE {
                let _ = stream.write_all(&frame(OP_CLOSE, &[]));
                let _ = stream.flush();
                break 'conn;
            }

            let effective_op = if op == 0 { frag_op } else { op };
            if op != 0 {
                frag_op = op;
                frag_buf.clear();
            }
            if frag_buf.len().saturating_add(payload.len()) > MESSAGE_MAX {
                let _ = stream.write_all(&frame(OP_CLOSE, &1009u16.to_be_bytes()));
                let _ = stream.flush();
                break 'conn;
            }
            frag_buf.extend_from_slice(&payload);

            if fin {
                if (effective_op == OP_TEXT || effective_op == OP_BINARY)
                    && let Ok(text) = std::str::from_utf8(&frag_buf)
                {
                    let reply = handle_ws_text_frame(text, &host);
                    let _ = tx.send(Arc::from(reply));
                }
                frag_buf.clear();
                frag_op = 0;
            }
        }

        if !drain_outgoing(&mut stream, &rx) {
            break 'conn;
        }

        match stream.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => {
                if read_buf.len().saturating_add(n) > MESSAGE_MAX {
                    break;
                }
                read_buf.extend_from_slice(&tmp[..n]);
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

    lock_ordered(state(), LockLevel::SdkState, "pragma.ws")
        .sockets
        .remove(&conn_id);
}

/// Upgrades a cleartext HTTP request (e.g. `ws://<host>:10000/v1/ws`) to a Pragma WebSocket.
pub fn serve_plain(conn: TcpStream, req: &Request, initial: Vec<u8>) {
    serve_stream(conn, req, initial, |s, d| {
        let _ = s.set_read_timeout(d);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ws_rpc_frame_and_rejects_malformed_or_oversized() {
        let ok = handle_ws_text_frame(
            r#"{"requestId":42,"type":"PlayerSessionRpc.HeartbeatV1Request","payload":{}}"#,
            "api.pragma.gg",
        );
        let j_ok = Json::parse(&ok).expect("json");
        assert_eq!(j_ok.get("response").get("requestId").as_u64(), Some(42));
        assert_eq!(
            j_ok.get("response").get_str("type"),
            Some("PlayerSessionRpc.HeartbeatV1Response")
        );

        let nested = handle_ws_text_frame(
            r#"{"sequenceNumber":5,"request":{"requestId":43,"type":"PlayerSessionRpc.HeartbeatV1Request","payload":{}}}"#,
            "api.pragma.gg",
        );
        let j_nested = Json::parse(&nested).expect("json");
        assert_eq!(j_nested.get("response").get("requestId").as_u64(), Some(43));
        assert_eq!(
            j_nested.get("response").get_str("type"),
            Some("PlayerSessionRpc.HeartbeatV1Response")
        );

        let bad = handle_ws_text_frame("{not json", "api.pragma.gg");
        let j_bad = Json::parse(&bad).expect("json");
        assert_eq!(
            j_bad.get("serviceError").get_str("status"),
            Some("ERROR_INVALID_REQUEST")
        );

        let huge = "a".repeat(MESSAGE_MAX + 1);
        let over = handle_ws_text_frame(&huge, "api.pragma.gg");
        let j_over = Json::parse(&over).expect("json");
        assert_eq!(
            j_over.get("serviceError").get_str("status"),
            Some("ERROR_PAYLOAD_TOO_LARGE")
        );
    }

    #[test]
    fn extracts_token_from_header_or_query() {
        let req_h = Request {
            method: "GET".to_string(),
            path: "/v1/ws".to_string(),
            headers: vec![("Authorization".to_string(), "Bearer tok-header".to_string())],
            body: Vec::new(),
        };
        assert_eq!(extract_ws_token(&req_h).as_deref(), Some("tok-header"));

        let req_q = Request {
            method: "GET".to_string(),
            path: "/v1/ws?token=tok-query&foo=bar".to_string(),
            headers: Vec::new(),
            body: Vec::new(),
        };
        assert_eq!(extract_ws_token(&req_q).as_deref(), Some("tok-query"));
    }

    fn broadcast_test_lock() -> std::sync::MutexGuard<'static, ()> {
        static TEST_LOCK: OnceLock<std::sync::Mutex<()>> = OnceLock::new();
        TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[test]
    fn broadcast_notification_with_no_sockets_is_a_noop() {
        let _guard = broadcast_test_lock();
        {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.ws");
            st.sockets.clear();
        }
        broadcast_notification("TestNotif", Json::str("x".repeat(4096)));
        broadcast_notification("TestNotif", Json::obj(Vec::new()));
    }

    #[test]
    fn broadcast_notification_shares_arc_across_max_sockets_and_skips_dropped() {
        let _guard = broadcast_test_lock();
        let mut ids = Vec::with_capacity(MAX_SOCKETS);
        let mut rxs = Vec::with_capacity(MAX_SOCKETS);
        {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.ws");
            st.sockets.clear();
            for _ in 0..MAX_SOCKETS {
                let id = next_conn_id();
                let (tx, rx) = mpsc::channel();
                st.sockets.insert(id, tx);
                ids.push(id);
                rxs.push(rx);
            }
        }

        let data = "a".repeat(4096);
        let payload = Json::obj(vec![("data", Json::str(data.clone()))]);
        broadcast_notification("PartyUpdate", payload);
        let mut first: Option<Arc<str>> = None;
        for rx in &rxs {
            let msg = rx.try_recv().expect("expected broadcast message");
            let j = Json::parse(&msg).expect("valid notification json");
            assert_eq!(j.get("notification").get_str("type"), Some("PartyUpdate"));
            assert_eq!(
                j.get("notification").get("payload").get_str("data"),
                Some(data.as_str())
            );
            if let Some(f) = &first {
                assert!(Arc::ptr_eq(f, &msg));
            } else {
                first = Some(msg);
            }
        }
        drop(first);

        // Drop half the receivers and verify active sockets still receive shared Arc<str>.
        let kept: Vec<_> = rxs
            .into_iter()
            .enumerate()
            .filter_map(|(i, rx)| if i % 2 == 0 { Some(rx) } else { None })
            .collect();
        let data2 = "b".repeat(4096);
        let payload2 = Json::obj(vec![("data", Json::str(data2.clone()))]);
        broadcast_notification("PartyUpdate", payload2);
        let mut delivered = Vec::with_capacity(kept.len());
        for rx in &kept {
            let msg = rx.try_recv().expect("active socket should receive msg");
            let j = Json::parse(&msg).expect("valid notification json");
            assert_eq!(j.get("notification").get_str("type"), Some("PartyUpdate"));
            assert_eq!(
                j.get("notification").get("payload").get_str("data"),
                Some(data2.as_str())
            );
            delivered.push(msg);
        }
        if let Some(f) = delivered.first() {
            assert_eq!(Arc::strong_count(f), kept.len());
            assert!(delivered.iter().all(|m| Arc::ptr_eq(f, m)));
        }

        let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.ws");
        for id in ids {
            st.sockets.remove(&id);
        }
    }
}
