//! coherence Cloud WebSocket (`wss://<host>/v1/play/ws`) and background
//! `Front::Coherence` LAN event/packet pump.
//!
//! Wire framing matches `Coherence.Cloud.WebSocketManager`:
//! - Client -> Server text frame: `<RequestMeta JSON>\n<body JSON>`
//! - Server -> Client text frame: `<ResponseMeta JSON>\n<body JSON>`
//!   - RPC responses echo `id` and `requestId` (`X-Coherence-Request-ID`).
//!   - Server pushes use `id: 0`, `requestId: "<topic path>"` (e.g. `/lobbies/play`),
//!     `code: 200`, and a strictly monotonic numeric `resume_id` string.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Event, Lan, Lobby, PeerId};

use crate::https::Request;
use crate::net::Front;
use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::json::Json;
use crate::util::ws::{
    OP_BINARY, OP_CLOSE, OP_PING, OP_PONG, OP_TEXT, accept_key, frame, parse_frame,
};

use super::auth::unix_ms;
use super::{CHAT_SOCK, INVITE_SOCK, RS_SOCK, SIG_SOCK, dispatch_play_request, lobbies, rs};

/// Poll interval for coherence Cloud WebSocket event checks.
pub const POLL: Duration = Duration::from_millis(25);
const PUMP_POLL: Duration = Duration::from_millis(20);
const MESSAGE_MAX: usize = 1 << 20;
const MAX_SOCKETS: usize = 32;
const MAX_PENDING_SEARCHES: usize = 128;
const MAX_EARLY_SEARCHES: usize = 32;
const EARLY_SEARCH_TTL: Duration = Duration::from_secs(5);

#[derive(Default)]
struct WsState {
    sockets: HashMap<u64, Sender<String>>,
    search_waiters: HashMap<u64, Sender<Vec<Lobby>>>,
    early_searches: HashMap<u64, (Instant, Vec<Lobby>)>,
}

fn state() -> &'static Mutex<WsState> {
    static STATE: OnceLock<Mutex<WsState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("coherence.ws", WsState::default()))
}

fn next_conn_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn next_resume_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed).to_string()
}

/// Formats a coherence Cloud WebSocket text frame (`<ResponseMeta>\n<body>`).
pub fn format_ws_frame(id: i64, request_id: &str, code: u16, body: &str) -> String {
    let meta = Json::obj(vec![
        ("id", Json::int(id)),
        ("requestId", Json::str(request_id)),
        ("code", Json::int(i64::from(code))),
        ("ts", Json::int(unix_ms())),
        ("resume_id", Json::str(next_resume_id())),
    ])
    .to_string();
    format!("{meta}\n{body}")
}

/// Broadcasts a server push notification (`id: 0`, `requestId: topic`) to all connected
/// coherence Cloud WebSocket sessions.
pub fn broadcast_push(topic: &str, body_json: &str) {
    let text = format_ws_frame(0, topic, 200, body_json);
    let txs: Vec<Sender<String>> = {
        let st = lock_ordered(state(), LockLevel::SdkState, "coherence.ws");
        st.sockets.values().cloned().collect()
    };
    for tx in txs {
        let _ = tx.send(text.clone());
    }
}

/// RAII guard for a pending `Event::SearchDone` waiter; removes the waiter on drop.
pub struct SearchWaiter {
    search_id: u64,
    rx: Receiver<Vec<Lobby>>,
}

impl SearchWaiter {
    /// Waits up to `timeout` for the matching `Event::SearchDone` lobby list.
    pub fn recv_timeout(&self, timeout: Duration) -> Result<Vec<Lobby>, mpsc::RecvTimeoutError> {
        self.rx.recv_timeout(timeout)
    }
}

impl Drop for SearchWaiter {
    fn drop(&mut self) {
        lock_ordered(state(), LockLevel::SdkState, "coherence.ws")
            .search_waiters
            .remove(&self.search_id);
    }
}

/// Registers a bounded one-shot waiter for `Event::SearchDone` on `search_id`.
pub fn register_search_waiter(search_id: u64) -> SearchWaiter {
    let (tx, rx) = mpsc::channel();
    let early = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.ws");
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

/// Ensures the background `Front::Coherence` LAN event/packet pump thread is running.
pub fn ensure_pump() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        crate::net::subscribe(Front::Coherence);
        if let Err(e) = std::thread::Builder::new()
            .name("peerparty-coherence-pump".into())
            .spawn(pump_loop)
        {
            crate::log!("coherence: could not start event pump: {e}");
        }
    });
}

fn pump_loop() {
    loop {
        if let Some(lan) = crate::net::lan_if_started() {
            for ev in crate::net::take(Front::Coherence) {
                handle_lan_event(lan, ev);
            }
            while let Some(pkt) = lan.receive_where(None, |s| {
                s == RS_SOCK || s == SIG_SOCK || s == CHAT_SOCK || s == INVITE_SOCK
            }) {
                handle_lan_packet(pkt.peer, &pkt.socket, &pkt.data);
            }
        }
        crate::net::wait_events(Front::Coherence, PUMP_POLL);
    }
}

fn handle_lan_event(lan: &Lan, ev: Event) {
    match ev {
        Event::ChanRequest { peer, socket } => {
            if socket == RS_SOCK
                || socket == SIG_SOCK
                || socket == CHAT_SOCK
                || socket == INVITE_SOCK
            {
                lan.accept(peer, &socket);
            }
        }
        Event::SearchDone { search, results } => {
            let waiter = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.ws");
                if let Some(tx) = st.search_waiters.remove(&search) {
                    Some(tx)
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
            if let Some(tx) = waiter {
                let _ = tx.send(results);
            }
        }
        Event::PeerJoined(peer) | Event::PresenceChanged(peer) => {
            lobbies::notify_peer_presence(peer, true);
        }
        Event::PeerLeft(peer) => {
            lobbies::notify_peer_presence(peer, false);
        }
        _ => {}
    }
}

/// Rewrites `room.host.ip` and `room.host.port` in a relayed `/lobbies/play` push
/// payload to this peer's local Replication Server endpoint so remote LAN clients
/// connect to their own RS instance rather than the host's ephemeral loopback port.
fn rewrite_play_push_endpoint(text: &str, rs_ip: &str, rs_port: u16) -> Option<String> {
    let mut root = Json::parse(text)?;
    if let Json::Obj(fields) = &mut root
        && let Some((_, Json::Obj(room_fields))) = fields.iter_mut().find(|(k, _)| k == "room")
        && let Some((_, Json::Obj(host_fields))) = room_fields.iter_mut().find(|(k, _)| k == "host")
    {
        for (k, v) in host_fields.iter_mut() {
            if k == "ip" {
                *v = Json::str(rs_ip);
            } else if k == "port" {
                *v = Json::int(i64::from(rs_port));
            }
        }
    }
    Some(root.to_string())
}

fn handle_lan_packet(from: PeerId, socket: &str, data: &[u8]) {
    if data.is_empty() {
        return;
    }
    if socket == RS_SOCK {
        rs::ingest_lan_rs_packet(from, data);
    } else if socket == SIG_SOCK {
        if let Ok(text) = std::str::from_utf8(data) {
            let (rs_ip, rs_port) = rs::rs_endpoint();
            if let Some(rewritten) = rewrite_play_push_endpoint(text, &rs_ip, rs_port) {
                broadcast_push("/lobbies/play", &rewritten);
            }
        }
    } else if socket == CHAT_SOCK {
        if let Ok(text) = std::str::from_utf8(data) {
            broadcast_push("/lobbies/messages", text);
        }
    } else if socket == INVITE_SOCK
        && let Ok(text) = std::str::from_utf8(data)
    {
        broadcast_push("/friends/lobby-invite", text);
    }
}

/// Processes a single coherence Cloud WebSocket RPC text frame and returns the
/// formatted `<ResponseMeta>\n<body>` response frame.
pub fn handle_ws_text_frame(frame_text: &str) -> Option<String> {
    let (meta_str, body_str) = match frame_text.split_once('\n') {
        Some((m, b)) => (m.trim(), b),
        None => (frame_text.trim(), ""),
    };
    let meta = Json::parse(meta_str)?;
    let id = meta.get("id").as_i64().unwrap_or(0);
    let method = meta.get_str("method").unwrap_or("GET").to_ascii_uppercase();
    let path = meta.get_str("path").unwrap_or("/");
    let req_id = meta
        .get("headers")
        .get_str("X-Coherence-Request-ID")
        .or_else(|| meta.get("headers").get_str("x-coherence-request-id"))
        .unwrap_or("");
    let (code, resp_body) = dispatch_play_request(&method, path, body_str);
    Some(format_ws_frame(id, req_id, code, &resp_body))
}

fn drain_outgoing<S: Write>(tls: &mut S, rx: &Receiver<String>) -> bool {
    loop {
        match rx.try_recv() {
            Ok(text) => {
                if tls.write_all(&frame(OP_TEXT, text.as_bytes())).is_err() || tls.flush().is_err()
                {
                    return false;
                }
            }
            Err(TryRecvError::Empty) => return true,
            Err(TryRecvError::Disconnected) => return false,
        }
    }
}

/// Serves an upgraded WebSocket stream for coherence Cloud (`/v1/play/ws`).
pub fn serve_stream<S: Read + Write>(mut tls: S, req: &Request, initial: Vec<u8>) {
    ensure_pump();

    let Some(key) = req.header("sec-websocket-key") else {
        return;
    };
    let accept = accept_key(key);
    let handshake = format!(
        "HTTP/1.1 101 Switching Protocols\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Accept: {accept}\r\n\r\n"
    );
    if tls.write_all(handshake.as_bytes()).is_err() || tls.flush().is_err() {
        return;
    }

    let conn_id = next_conn_id();
    let (tx, rx) = mpsc::channel::<String>();

    let registered = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "coherence.ws");
        if st.sockets.len() >= MAX_SOCKETS {
            false
        } else {
            st.sockets.insert(conn_id, tx.clone());
            true
        }
    };
    if !registered {
        let _ = tls.write_all(&frame(OP_CLOSE, &1013u16.to_be_bytes()));
        return;
    }

    let mut read_buf = initial;
    let mut frag_op: u8 = 0;
    let mut frag_buf: Vec<u8> = Vec::new();
    let mut tmp = [0u8; 4096];

    'conn: loop {
        if !drain_outgoing(&mut tls, &rx) {
            break 'conn;
        }

        while let Some((fin, op, payload, consumed)) = parse_frame(&read_buf) {
            read_buf.drain(..consumed);

            if op == OP_PING {
                if tls.write_all(&frame(OP_PONG, &payload)).is_err() || tls.flush().is_err() {
                    break 'conn;
                }
                continue;
            }
            if op == OP_PONG {
                continue;
            }
            if op == OP_CLOSE {
                let _ = tls.write_all(&frame(OP_CLOSE, &[]));
                let _ = tls.flush();
                break 'conn;
            }

            let effective_op = if op == 0 { frag_op } else { op };
            if op != 0 {
                frag_op = op;
                frag_buf.clear();
            }
            if frag_buf.len().saturating_add(payload.len()) > MESSAGE_MAX {
                let _ = tls.write_all(&frame(OP_CLOSE, &1009u16.to_be_bytes()));
                break 'conn;
            }
            frag_buf.extend_from_slice(&payload);

            if fin {
                if (effective_op == OP_TEXT || effective_op == OP_BINARY)
                    && let Ok(text) = std::str::from_utf8(&frag_buf)
                    && let Some(reply) = handle_ws_text_frame(text)
                {
                    let _ = tx.send(reply);
                }
                frag_buf.clear();
                frag_op = 0;
            }
        }

        if !drain_outgoing(&mut tls, &rx) {
            break 'conn;
        }

        match tls.read(&mut tmp) {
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
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            Err(_) => break,
        }
    }

    lock_ordered(state(), LockLevel::SdkState, "coherence.ws")
        .sockets
        .remove(&conn_id);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ws_text_frame_routes_login_and_returns_response_meta() {
        let req = r#"{"id":7,"method":"POST","headers":{"X-Coherence-Request-ID":"req-42"},"path":"/login/guest"}
{"username":"tester"}"#;
        let resp = handle_ws_text_frame(req).expect("ws response");
        let (meta_line, body_line) = resp.split_once('\n').expect("two lines");
        let meta = Json::parse(meta_line).expect("meta json");
        assert_eq!(meta.get("id").as_i64(), Some(7));
        assert_eq!(meta.get_str("requestId"), Some("req-42"));
        assert_eq!(meta.get("code").as_i64(), Some(200));
        assert!(meta.get_str("resume_id").is_some_and(|s| !s.is_empty()));

        let body = Json::parse(body_line).expect("body json");
        assert_eq!(body.get_str("username"), Some("tester"));
    }

    #[test]
    fn ws_resume_id_is_strictly_monotonic() {
        let a: u64 = next_resume_id().parse().expect("u64");
        let b: u64 = next_resume_id().parse().expect("u64");
        assert!(b > a);
    }

    #[test]
    fn play_push_rewrites_host_endpoint_to_local_rs() {
        let remote_push = r#"{"lobby_id":"lob-1","room":{"unique_id":42,"host":{"ip":"127.0.0.1","port":55555,"region":"lan"}}}"#;
        let rewritten =
            rewrite_play_push_endpoint(remote_push, "127.0.0.1", 49152).expect("rewritten");
        let parsed = Json::parse(&rewritten).expect("json");
        assert_eq!(
            parsed.get("room").get("host").get_str("ip"),
            Some("127.0.0.1")
        );
        assert_eq!(
            parsed.get("room").get("host").get("port").as_i64(),
            Some(49152)
        );
        assert_eq!(
            parsed.get("room").get("host").get_str("region"),
            Some("lan")
        );
        assert!(rewrite_play_push_endpoint("not json", "127.0.0.1", 49152).is_none());
    }

    #[test]
    fn ws_text_frame_handles_malformed_and_lowercase_request_id() {
        assert!(handle_ws_text_frame("").is_none());
        assert!(handle_ws_text_frame("not json\n{}").is_none());

        let req = r#"{"id":9,"method":"get","headers":{"x-coherence-request-id":"lc-1"},"path":"/v1/play/health"}"#;
        let resp = handle_ws_text_frame(req).expect("response");
        let (meta_line, body_line) = resp.split_once('\n').expect("two lines");
        let meta = Json::parse(meta_line).expect("meta");
        assert_eq!(meta.get("id").as_i64(), Some(9));
        assert_eq!(meta.get_str("requestId"), Some("lc-1"));
        assert_eq!(meta.get("code").as_i64(), Some(200));
        assert_eq!(body_line, "{}");

        // Billing refusal over WebSocket returns code 403 inside ResponseMeta.
        let refused =
            handle_ws_text_frame(r#"{"id":10,"method":"GET","path":"/v1/play/billing/invoices"}"#)
                .expect("refused response");
        let (rm, _) = refused.split_once('\n').expect("two lines");
        assert_eq!(
            Json::parse(rm).expect("meta").get("code").as_i64(),
            Some(403)
        );
    }

    struct DuplexMock {
        read_buf: std::io::Cursor<Vec<u8>>,
        written: Vec<u8>,
    }

    impl Read for DuplexMock {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.read_buf.read(buf)
        }
    }

    impl Write for DuplexMock {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.written.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn serve_stream_upgrades_and_echoes_ping_and_rpc() {
        let mut incoming = Vec::new();
        incoming.extend_from_slice(&frame(OP_PING, b"ok"));
        incoming.extend_from_slice(&frame(
            OP_TEXT,
            br#"{"id":3,"method":"GET","path":"/health"}"#,
        ));
        incoming.extend_from_slice(&frame(OP_CLOSE, &[]));

        let mock = DuplexMock {
            read_buf: std::io::Cursor::new(incoming),
            written: Vec::new(),
        };
        let req = Request {
            method: "GET".to_string(),
            path: "/v1/play/ws".to_string(),
            headers: vec![(
                "Sec-WebSocket-Key".to_string(),
                "dGhlIHNhbXBsZSBub25jZQ==".to_string(),
            )],
            body: Vec::new(),
        };
        let mut stream = mock;
        serve_stream(&mut stream, &req, Vec::new());
        let out = String::from_utf8_lossy(&stream.written);
        assert!(out.starts_with("HTTP/1.1 101 Switching Protocols"));
        assert!(out.contains("Sec-WebSocket-Accept:"));
    }

    #[test]
    fn search_waiter_removes_entry_on_drop() {
        let waiter = register_search_waiter(888_002);
        assert!(
            lock_ordered(state(), LockLevel::SdkState, "coherence.ws")
                .search_waiters
                .contains_key(&888_002)
        );
        drop(waiter);
        assert!(
            !lock_ordered(state(), LockLevel::SdkState, "coherence.ws")
                .search_waiters
                .contains_key(&888_002)
        );
    }
}
