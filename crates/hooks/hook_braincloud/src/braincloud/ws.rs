//! brainCloud RTT WebSocket gateway and background `Front::BrainCloud` LAN event/packet pump.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TryRecvError};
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

use super::auth::{is_refused_http_path, local_cx_id, profile_id_of};
use super::{CHAT_SOCK, SIGNAL_SOCK, lobbies, social};

const POLL: Duration = Duration::from_millis(25);
const PUMP_POLL: Duration = Duration::from_millis(20);
/// Maximum WebSocket message payload size accepted on a brainCloud RTT socket.
pub const MESSAGE_MAX: usize = 1 << 20;
const MAX_READ_BUF: usize = MESSAGE_MAX + 64;
const MAX_SOCKETS: usize = 32;
const MAX_OUTGOING_QUEUE: usize = 64;
const MAX_PENDING_SEARCHES: usize = 128;
const MAX_EARLY_SEARCHES: usize = 32;
const EARLY_SEARCH_TTL: Duration = Duration::from_secs(5);

#[derive(Default)]
struct WsState {
    sockets: HashMap<u64, SyncSender<String>>,
    search_waiters: HashMap<u64, Sender<Vec<Lobby>>>,
    early_searches: HashMap<u64, (Instant, Vec<Lobby>)>,
}

fn state() -> &'static Mutex<WsState> {
    static STATE: OnceLock<Mutex<WsState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("braincloud.ws", WsState::default()))
}

fn next_conn_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Broadcasts a brainCloud RTT event (`{ "service", "operation", "data" }`) to all
/// connected local RTT WebSocket clients.
pub fn broadcast_rtt(service: &str, operation: &str, data: Json) {
    let text = Json::obj(vec![
        ("service", Json::str(service)),
        ("operation", Json::str(operation)),
        ("data", data),
    ])
    .to_string();
    let txs: Vec<(u64, SyncSender<String>)> = {
        let st = lock_ordered(state(), LockLevel::SdkState, "braincloud.ws");
        st.sockets
            .iter()
            .map(|(id, tx)| (*id, tx.clone()))
            .collect()
    };
    let mut stalled = Vec::new();
    for (id, tx) in txs {
        if tx.try_send(text.clone()).is_err() {
            stalled.push(id);
        }
    }
    if !stalled.is_empty() {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.ws");
        for id in stalled {
            st.sockets.remove(&id);
        }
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
        lock_ordered(state(), LockLevel::SdkState, "braincloud.ws")
            .search_waiters
            .remove(&self.search_id);
    }
}

/// Registers a bounded one-shot waiter for `Event::SearchDone` on `search_id`.
pub fn register_search_waiter(search_id: u64) -> SearchWaiter {
    let (tx, rx) = mpsc::channel();
    let early = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.ws");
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

/// Starts the background `Front::BrainCloud` LAN event/packet pump once.
pub fn ensure_pump() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        let _ = std::thread::Builder::new()
            .name("braincloud-lan-pump".into())
            .spawn(pump_loop);
    });
}

fn pump_loop() {
    crate::net::subscribe(Front::BrainCloud);
    loop {
        let mut had_work = false;
        if let Some(lan) = crate::net::lan_if_started() {
            for ev in crate::net::take(Front::BrainCloud) {
                had_work = true;
                handle_lan_event(lan, ev);
            }
            while let Some(pkt) = lan.receive_where(None, |s| s == SIGNAL_SOCK) {
                had_work = true;
                lobbies::on_lan_signal(&pkt.data);
            }
            while let Some(pkt) = lan.receive_where(None, |s| s == CHAT_SOCK) {
                had_work = true;
                social::on_lan_chat_packet(&pkt.data);
            }
        }
        if !had_work {
            crate::net::wait_events(Front::BrainCloud, PUMP_POLL);
        }
    }
}

fn handle_lan_event(lan: &Lan, ev: Event) {
    match ev {
        Event::ChanRequest { peer, socket } => {
            if socket == SIGNAL_SOCK || socket == CHAT_SOCK {
                lan.accept(peer, &socket);
            }
        }
        Event::SearchDone { search, results } => {
            let waiter = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.ws");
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
            social::on_lan_peer_presence(profile_id_of(peer_id), true);
        }
        Event::PeerLeft(peer_id) => {
            social::on_lan_peer_presence(profile_id_of(peer_id), false);
        }
        Event::LobbyUpdated { lobby: lobby_id } => {
            if let Some(lobby) = lan.lobby(&lobby_id) {
                lobbies::on_lan_lobby_updated(&lobby);
            }
        }
        _ => {}
    }
}

/// Handles a single incoming brainCloud RTT WebSocket JSON text frame.
/// Returns `Some(reply_json)` if a response should be sent, or `None` if no reply is needed.
pub fn handle_rtt_text_frame(text: &str) -> Option<String> {
    if text.len() > MESSAGE_MAX {
        return Some(
            Json::obj(vec![
                ("service", Json::str("rtt")),
                ("operation", Json::str("ERROR")),
                (
                    "data",
                    Json::obj(vec![("message", Json::str("frame exceeds limit"))]),
                ),
            ])
            .to_string(),
        );
    }
    let msg = Json::parse(text)?;
    let svc = msg.get_str("service").unwrap_or("");
    let op = msg.get_str("operation").unwrap_or("").to_ascii_uppercase();

    if svc.eq_ignore_ascii_case("rtt") {
        match op.as_str() {
            "CONNECT" => {
                let cx_id = local_cx_id();
                return Some(
                    Json::obj(vec![
                        ("service", Json::str("rtt")),
                        ("operation", Json::str("CONNECT")),
                        (
                            "data",
                            Json::obj(vec![
                                ("cxId", Json::str(&cx_id)),
                                ("heartbeatSeconds", Json::int(30)),
                                ("maxKillCount", Json::int(5)),
                            ]),
                        ),
                    ])
                    .to_string(),
                );
            }
            "HEARTBEAT" => {
                return Some(
                    Json::obj(vec![
                        ("service", Json::str("rtt")),
                        ("operation", Json::str("HEARTBEAT")),
                        ("data", Json::Null),
                    ])
                    .to_string(),
                );
            }
            _ => return None,
        }
    }
    None
}

fn drain_outgoing<S: Write>(stream: &mut S, rx: &Receiver<String>) -> bool {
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

/// Runs a brainCloud RTT WebSocket session on an upgraded stream until it closes.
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
    let (tx, rx) = mpsc::sync_channel::<String>(MAX_OUTGOING_QUEUE);

    let registered = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.ws");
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

            if op == 0 && frag_op == 0 {
                let _ = stream.write_all(&frame(OP_CLOSE, &1002u16.to_be_bytes()));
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
                    && let Some(reply) = handle_rtt_text_frame(text)
                    && tx.try_send(reply).is_err()
                {
                    break 'conn;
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
                if read_buf.len().saturating_add(n) > MAX_READ_BUF {
                    let _ = stream.write_all(&frame(OP_CLOSE, &1009u16.to_be_bytes()));
                    let _ = stream.flush();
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

    lock_ordered(state(), LockLevel::SdkState, "braincloud.ws")
        .sockets
        .remove(&conn_id);
}

/// Upgrades a cleartext HTTP request to a brainCloud RTT WebSocket connection.
pub fn serve_plain(conn: TcpStream, req: &Request, initial: Vec<u8>) {
    serve_stream(conn, req, initial, |s, d| {
        let _ = s.set_read_timeout(d);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_rtt_connect_and_heartbeat() {
        let connect = handle_rtt_text_frame(
            r#"{"service":"rtt","operation":"CONNECT","data":{"appId":"12345","profileId":"p1","sessionId":"s1","auth":{"ticket":"t"}}}"#,
        )
        .expect("connect reply");
        let j = Json::parse(&connect).expect("json");
        assert_eq!(j.get_str("service"), Some("rtt"));
        assert_eq!(j.get_str("operation"), Some("CONNECT"));
        assert!(j.get("data").get_str("cxId").is_some());

        let hb = handle_rtt_text_frame(r#"{"service":"rtt","operation":"HEARTBEAT","data":null}"#)
            .expect("heartbeat reply");
        let j_hb = Json::parse(&hb).expect("json");
        assert_eq!(j_hb.get_str("operation"), Some("HEARTBEAT"));
    }

    #[test]
    fn rtt_text_frame_rejects_malformed_and_unknown_messages() {
        assert!(handle_rtt_text_frame("").is_none());
        assert!(handle_rtt_text_frame("not json").is_none());
        assert!(handle_rtt_text_frame("[]").is_none());
        assert!(handle_rtt_text_frame(r#"{"service":"other","operation":"CONNECT"}"#).is_none());
        assert!(handle_rtt_text_frame(r#"{"service":"rtt","operation":"NO_SUCH_OP"}"#).is_none());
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
    fn serve_stream_handles_refused_path_missing_key_and_upgrade_roundtrip() {
        // Refused path -> 403
        let mut refused = DuplexMock {
            read_buf: std::io::Cursor::new(Vec::new()),
            written: Vec::new(),
        };
        serve_stream(
            &mut refused,
            &Request {
                method: "GET".to_string(),
                path: "/s2sdispatcher".to_string(),
                headers: vec![(
                    "Sec-WebSocket-Key".to_string(),
                    "dGhlIHNhbXBsZSBub25jZQ==".to_string(),
                )],
                body: Vec::new(),
            },
            Vec::new(),
            |_, _| {},
        );
        assert!(String::from_utf8_lossy(&refused.written).starts_with("HTTP/1.1 403"));

        // Missing Sec-WebSocket-Key -> 400
        let mut no_key = DuplexMock {
            read_buf: std::io::Cursor::new(Vec::new()),
            written: Vec::new(),
        };
        serve_stream(
            &mut no_key,
            &Request {
                method: "GET".to_string(),
                path: "/ws".to_string(),
                headers: Vec::new(),
                body: Vec::new(),
            },
            Vec::new(),
            |_, _| {},
        );
        assert!(String::from_utf8_lossy(&no_key.written).starts_with("HTTP/1.1 400"));

        // Valid upgrade + ping + heartbeat + close
        let mut incoming = Vec::new();
        incoming.extend_from_slice(&frame(OP_PING, b"hi"));
        incoming.extend_from_slice(&frame(
            OP_TEXT,
            br#"{"service":"rtt","operation":"HEARTBEAT","data":null}"#,
        ));
        incoming.extend_from_slice(&frame(OP_CLOSE, &[]));

        let mut ok_stream = DuplexMock {
            read_buf: std::io::Cursor::new(incoming),
            written: Vec::new(),
        };
        serve_stream(
            &mut ok_stream,
            &Request {
                method: "GET".to_string(),
                path: "/ws".to_string(),
                headers: vec![(
                    "Sec-WebSocket-Key".to_string(),
                    "dGhlIHNhbXBsZSBub25jZQ==".to_string(),
                )],
                body: Vec::new(),
            },
            Vec::new(),
            |_, _| {},
        );
        let out = String::from_utf8_lossy(&ok_stream.written);
        assert!(out.starts_with("HTTP/1.1 101 Switching Protocols"));
        assert!(out.contains("Sec-WebSocket-Accept:"));
    }

    #[test]
    fn register_search_waiter_cleans_up_on_drop() {
        let waiter = register_search_waiter(999_001);
        assert!(
            lock_ordered(state(), LockLevel::SdkState, "braincloud.ws")
                .search_waiters
                .contains_key(&999_001)
        );
        drop(waiter);
        assert!(
            !lock_ordered(state(), LockLevel::SdkState, "braincloud.ws")
                .search_waiters
                .contains_key(&999_001)
        );
    }
}
