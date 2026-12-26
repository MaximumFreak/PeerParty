//! Normcore Matcher WebSocket gateway (`wss://<host>/...`) and background
//! `Front::Normcore` LAN event/packet pump.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, OnceLock};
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

use super::matcher::{error_json, handle_matcher_message, is_commerce_or_billing_path};
use super::{AUDIO_SOCK, DATA_SOCK, SIG_SOCK};

/// Read-timeout polling interval for Normcore Matcher WebSocket connections.
pub const POLL: Duration = Duration::from_millis(25);
const PUMP_POLL: Duration = Duration::from_millis(20);
const MESSAGE_MAX: usize = 1 << 20;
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
    STATE.get_or_init(|| Mutex::new("normcore.ws", WsState::default()))
}

fn next_conn_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Broadcasts a text frame to all active Normcore Matcher WebSocket connections.
pub fn broadcast(text: &str) {
    let senders: Vec<Sender<Arc<str>>> = {
        let st = lock_ordered(state(), LockLevel::SdkState, "normcore.ws");
        st.sockets.values().cloned().collect()
    };
    if senders.is_empty() {
        return;
    }
    let payload: Arc<str> = Arc::from(text);
    for tx in senders {
        let _ = tx.send(Arc::clone(&payload));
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
        let mut st = lock_ordered(state(), LockLevel::SdkState, "normcore.ws");
        st.search_waiters.remove(&self.search_id);
    }
}

/// Registers a bounded one-shot waiter for `Event::SearchDone` on `search_id`.
pub fn register_search_waiter(search_id: u64) -> SearchWaiter {
    let (tx, rx) = mpsc::channel();
    let early = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "normcore.ws");
        if let Some((_, found)) = st.early_searches.remove(&search_id) {
            Some(found)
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
    if let Some(found) = early {
        let _ = tx.send(found);
    }
    SearchWaiter { search_id, rx }
}

/// Ensures the background `Front::Normcore` LAN event/packet pump thread is running.
pub fn ensure_pump() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        if let Err(e) = std::thread::Builder::new()
            .name("peerparty-normcore-pump".into())
            .spawn(pump_loop)
        {
            crate::log!("normcore: failed to spawn pump thread: {e}");
        }
    });
}

fn pump_loop() {
    crate::net::subscribe(Front::Normcore);
    loop {
        let mut had_work = false;
        if let Some(lan) = crate::net::lan() {
            for ev in crate::net::take(Front::Normcore) {
                had_work = true;
                handle_lan_event(lan, ev);
            }
            while let Some(pkt) =
                lan.receive_where(None, |s| s == SIG_SOCK || s == DATA_SOCK || s == AUDIO_SOCK)
            {
                had_work = true;
                handle_lan_packet(pkt.peer, &pkt.socket, &pkt.data);
            }
        }
        if !had_work {
            std::thread::sleep(PUMP_POLL);
        }
    }
}

fn handle_lan_event(lan: &Lan, ev: Event) {
    match ev {
        Event::ChanRequest { peer, socket } => {
            if socket == SIG_SOCK || socket == DATA_SOCK || socket == AUDIO_SOCK {
                lan.accept(peer, &socket);
            }
        }
        Event::SearchDone { search, results } => {
            let waiter = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "normcore.ws");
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
        Event::LobbyUpdated { lobby: lobby_id } => {
            if let Some(lobby) = lan.lobby(&lobby_id)
                && lobby.namespace == super::ROOM_NS
            {
                let msg = Json::obj(vec![
                    ("event", Json::str("RoomUpdated")),
                    ("lanId", Json::str(&lobby.id)),
                ])
                .to_string();
                broadcast(&msg);
            }
        }
        _ => {}
    }
}

fn handle_lan_packet(from: PeerId, socket: &str, data: &[u8]) {
    if socket == DATA_SOCK {
        super::client::on_lan_packet(from, data);
    } else if socket == SIG_SOCK
        && let Ok(text) = std::str::from_utf8(data)
    {
        broadcast(text);
    }
}

fn drain_outgoing<S: Write>(stream: &mut S, rx: &Receiver<Arc<str>>) -> bool {
    loop {
        match rx.try_recv() {
            Ok(msg) => {
                let out = frame(OP_TEXT, msg.as_bytes());
                if stream.write_all(&out).is_err() || stream.flush().is_err() {
                    return false;
                }
            }
            Err(TryRecvError::Empty) => return true,
            Err(TryRecvError::Disconnected) => return false,
        }
    }
}

/// Upgrades a plain HTTP/1.1 connection (port 80 or 3000) into a Normcore Matcher WebSocket.
pub fn serve_plain(conn: TcpStream, req: &Request, initial: Vec<u8>) {
    let _ = conn.set_read_timeout(Some(POLL));
    serve_stream(conn, req, initial);
}

/// Upgrades an arbitrary `Read + Write` stream into a Normcore Matcher WebSocket session.
pub fn serve_stream<S: Read + Write>(mut stream: S, req: &Request, initial: Vec<u8>) {
    ensure_pump();

    if is_commerce_or_billing_path(&req.path) {
        let body = error_json(
            403,
            "ERR_COMMERCE_REFUSED",
            "commerce, billing, store, payment, and entitlement endpoints are refused locally",
        );
        let resp = format!(
            "HTTP/1.1 403 Forbidden\r\n\
             Content-Type: application/json\r\n\
             Content-Length: {}\r\n\
             Connection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = stream.write_all(resp.as_bytes());
        let _ = stream.flush();
        return;
    }

    let Some(key) = req.header("sec-websocket-key") else {
        let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n");
        let _ = stream.flush();
        return;
    };
    let host = req
        .header("host")
        .unwrap_or("normcore-matcher.normcore.io")
        .to_string();
    let accept = accept_key(key);
    let handshake = format!(
        "HTTP/1.1 101 Switching Protocols\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Accept: {accept}\r\n\r\n"
    );
    if stream.write_all(handshake.as_bytes()).is_err() || stream.flush().is_err() {
        return;
    }
    crate::log!("normcore ws: upgraded ({host}{})", req.path);

    let conn_id = next_conn_id();
    let (tx, rx) = mpsc::channel::<Arc<str>>();
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "normcore.ws");
        if st.sockets.len() >= MAX_SOCKETS
            && let Some(oldest) = st.sockets.keys().next().copied()
        {
            st.sockets.remove(&oldest);
        }
        st.sockets.insert(conn_id, tx);
    }

    let mut buf = initial;
    let mut frag_op: u8 = 0;
    let mut frag_buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];

    'conn: loop {
        if !drain_outgoing(&mut stream, &rx) {
            break 'conn;
        }

        while let Some((fin, opcode, payload, consumed)) = parse_frame(&buf) {
            buf.drain(..consumed);
            match opcode {
                OP_CLOSE => {
                    let close_frame = frame(OP_CLOSE, &[]);
                    let _ = stream.write_all(&close_frame);
                    let _ = stream.flush();
                    break 'conn;
                }
                OP_PING => {
                    let pong = frame(OP_PONG, &payload);
                    if stream.write_all(&pong).is_err() || stream.flush().is_err() {
                        break 'conn;
                    }
                }
                OP_PONG => {}
                0 | OP_TEXT | OP_BINARY => {
                    let effective_op = if opcode == 0 { frag_op } else { opcode };
                    if opcode != 0 {
                        frag_op = opcode;
                        frag_buf.clear();
                    } else if frag_op == 0 {
                        continue;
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
                            && let Some(reply) = handle_matcher_message(text, &host)
                        {
                            let out = frame(OP_TEXT, reply.as_bytes());
                            if stream.write_all(&out).is_err() || stream.flush().is_err() {
                                break 'conn;
                            }
                        }
                        frag_buf.clear();
                        frag_op = 0;
                    }
                }
                _ => {}
            }
        }

        if !drain_outgoing(&mut stream, &rx) {
            break 'conn;
        }

        match stream.read(&mut chunk) {
            Ok(0) => break 'conn,
            Ok(n) => {
                if buf.len().saturating_add(n) > MESSAGE_MAX {
                    let _ = stream.write_all(&frame(OP_CLOSE, &1009u16.to_be_bytes()));
                    let _ = stream.flush();
                    break 'conn;
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(_) => break 'conn,
        }
    }

    let mut st = lock_ordered(state(), LockLevel::SdkState, "normcore.ws");
    st.sockets.remove(&conn_id);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    struct MockStream {
        reader: Cursor<Vec<u8>>,
        written: Vec<u8>,
    }

    impl MockStream {
        fn new(incoming: Vec<u8>) -> Self {
            Self {
                reader: Cursor::new(incoming),
                written: Vec::new(),
            }
        }
    }

    impl Read for MockStream {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.reader.read(buf)
        }
    }

    impl Write for MockStream {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.written.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn client_frame(fin: bool, opcode: u8, payload: &[u8]) -> Vec<u8> {
        let mask = [0x12, 0x34, 0x56, 0x78];
        let mut out = Vec::new();
        out.push(if fin { 0x80 | opcode } else { opcode });
        let len = payload.len();
        if len < 126 {
            out.push(0x80 | (len as u8));
        } else {
            out.push(0x80 | 126);
            out.extend_from_slice(&(len as u16).to_be_bytes());
        }
        out.extend_from_slice(&mask);
        for (i, b) in payload.iter().enumerate() {
            out.push(b ^ mask[i % 4]);
        }
        out
    }

    fn ws_request(path: &str) -> Request {
        Request {
            method: "GET".into(),
            path: path.into(),
            headers: vec![
                ("Host".into(), "normcore-matcher.normcore.io:3000".into()),
                ("Upgrade".into(), "websocket".into()),
                (
                    "Sec-WebSocket-Key".into(),
                    "dGhlIHNhbXBsZSBub25jZQ==".into(),
                ),
            ],
            body: Vec::new(),
        }
    }

    #[test]
    fn refuses_commerce_paths_on_websocket_upgrade() {
        let _guard = broadcast_test_lock();
        let mut stream = MockStream::new(Vec::new());
        let req = ws_request("/v1/billing/ws");
        serve_stream(&mut stream, &req, Vec::new());
        let resp = String::from_utf8_lossy(&stream.written);
        assert!(resp.starts_with("HTTP/1.1 403 Forbidden"));
        assert!(resp.contains("ERR_COMMERCE_REFUSED"));
    }

    #[test]
    fn processes_pipelined_initial_and_fragmented_ws_frames() {
        let _guard = broadcast_test_lock();
        let msg = br#"{"requestGUID":"frag-1","action":"GetRegionsList"}"#;
        let split = msg.len() / 2;
        let initial = client_frame(false, OP_TEXT, &msg[..split]);
        let mut incoming = client_frame(true, 0, &msg[split..]);
        incoming.extend_from_slice(&client_frame(true, OP_CLOSE, &[]));

        let mut stream = MockStream::new(incoming);
        let req = ws_request("/");
        serve_stream(&mut stream, &req, initial);

        let sep = b"\r\n\r\n";
        let head_end = stream
            .written
            .windows(sep.len())
            .position(|w| w == sep)
            .map(|p| p + sep.len())
            .unwrap_or(0);
        let head = String::from_utf8_lossy(&stream.written[..head_end]);
        assert!(head.starts_with("HTTP/1.1 101 Switching Protocols"));

        let (fin, op, payload, _) =
            parse_frame(&stream.written[head_end..]).expect("expected RegionsList ws frame");
        assert!(fin);
        assert_eq!(op, OP_TEXT);
        let text = String::from_utf8_lossy(&payload);
        assert!(text.contains("\"requestGUID\":\"frag-1\""));
        assert!(text.contains("\"responseType\":\"RegionsList\""));
    }

    fn broadcast_test_lock() -> std::sync::MutexGuard<'static, ()> {
        static TEST_LOCK: OnceLock<std::sync::Mutex<()>> = OnceLock::new();
        TEST_LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[test]
    fn broadcast_with_no_sockets_is_a_noop() {
        let _guard = broadcast_test_lock();
        {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "normcore.ws");
            st.sockets.clear();
        }
        let payload = "x".repeat(4096);
        broadcast(&payload);
        broadcast("");
    }

    #[test]
    fn broadcast_delivers_large_bursts_to_max_sockets_via_shared_arc() {
        let _guard = broadcast_test_lock();
        let mut ids = Vec::with_capacity(MAX_SOCKETS);
        let mut rxs = Vec::with_capacity(MAX_SOCKETS);
        {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "normcore.ws");
            st.sockets.clear();
            for _ in 0..MAX_SOCKETS {
                let id = next_conn_id();
                let (tx, rx) = mpsc::channel();
                st.sockets.insert(id, tx);
                ids.push(id);
                rxs.push(rx);
            }
        }

        let room_msg = Json::obj(vec![
            ("event", Json::str("RoomUpdated")),
            ("lanId", Json::str("room-max-32")),
        ])
        .to_string();
        let payloads = [
            format!("{{\"sig\":\"{}\"}}", "a".repeat(4096)),
            format!("{{\"sig\":\"{}\"}}", "b".repeat(65_536)),
            room_msg,
        ];

        for _ in 0..8 {
            for payload in &payloads {
                broadcast(payload);
                let mut first: Option<Arc<str>> = None;
                for rx in &rxs {
                    let msg = rx.try_recv().expect("expected broadcast message");
                    assert_eq!(&*msg, payload.as_str());
                    if let Some(f) = &first {
                        assert!(Arc::ptr_eq(f, &msg));
                    } else {
                        first = Some(msg);
                    }
                }
            }
        }

        let mut st = lock_ordered(state(), LockLevel::SdkState, "normcore.ws");
        for id in ids {
            st.sockets.remove(&id);
        }
    }

    #[test]
    fn broadcast_handles_dropped_clients_without_affecting_active_sockets() {
        let _guard = broadcast_test_lock();
        let total = 8usize;
        let mut ids = Vec::with_capacity(total);
        let mut active_rxs = Vec::with_capacity(total / 2);
        {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "normcore.ws");
            st.sockets.clear();
            for idx in 0..total {
                let id = next_conn_id();
                let (tx, rx) = mpsc::channel();
                st.sockets.insert(id, tx);
                ids.push(id);
                if idx % 2 == 0 {
                    active_rxs.push(rx);
                } else {
                    drop(rx);
                }
            }
        }

        let payloads = ["c".repeat(4096), "d".repeat(65_536)];
        for payload in &payloads {
            broadcast(payload);
            let mut delivered = Vec::with_capacity(active_rxs.len());
            for rx in &active_rxs {
                let msg = rx.try_recv().expect("active socket should receive msg");
                assert_eq!(&*msg, payload.as_str());
                delivered.push(msg);
            }
            // Only the active receivers hold references; dropped receivers released theirs.
            if let Some(first) = delivered.first() {
                assert_eq!(Arc::strong_count(first), active_rxs.len());
            }
        }

        // Verify drain_outgoing frames shared Arc<str> payloads verbatim.
        let (tx, rx) = mpsc::channel::<Arc<str>>();
        let expected = "e".repeat(4096);
        tx.send(Arc::from(expected.as_str()))
            .expect("send to local rx");
        let mut stream = MockStream::new(Vec::new());
        assert!(drain_outgoing(&mut stream, &rx));
        let (fin, op, frame_payload, _) =
            parse_frame(&stream.written).expect("expected text ws frame");
        assert!(fin);
        assert_eq!(op, OP_TEXT);
        assert_eq!(frame_payload, expected.as_bytes());

        let mut st = lock_ordered(state(), LockLevel::SdkState, "normcore.ws");
        for id in ids {
            st.sockets.remove(&id);
        }
    }
}
