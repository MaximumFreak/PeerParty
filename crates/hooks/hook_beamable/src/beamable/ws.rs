//! Beamable WebSocket notification gateway (`wss://<host>/connect`) and background
//! `Front::Beamable` LAN event/packet pump.
//!
//! Notification frames use Beamable's standard JSON envelope:
//! `{"context": "<topic>", "messageFull": "<json-encoded payload>"}`.

use std::collections::HashMap;
use std::io::{self, Read, Write};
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

use super::auth::gamer_tag_of;
use super::{CHAT_SOCK, INVITE_SOCK, SIG_SOCK, social};

/// Read timeout poll interval for Beamable WebSocket streams.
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
    STATE.get_or_init(|| Mutex::new("beamable.ws", WsState::default()))
}

fn next_conn_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Formats a Beamable notification WebSocket text frame.
pub fn format_notification(context: &str, message_full: &str) -> String {
    Json::obj(vec![
        ("context", Json::str(context)),
        ("messageFull", Json::str(message_full)),
    ])
    .to_string()
}

/// Broadcasts a Beamable notification event to all connected local WebSocket clients.
pub fn broadcast_notification(context: &str, message_full: &str) {
    let txs: Vec<Sender<Arc<str>>> = {
        let st = lock_ordered(state(), LockLevel::SdkState, "beamable.ws");
        st.sockets.values().cloned().collect()
    };
    if txs.is_empty() {
        return;
    }
    let text: Arc<str> = Arc::from(format_notification(context, message_full));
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
        lock_ordered(state(), LockLevel::SdkState, "beamable.ws")
            .search_waiters
            .remove(&self.search_id);
    }
}

/// Registers a bounded one-shot waiter for `Event::SearchDone` on `search_id`.
pub fn register_search_waiter(search_id: u64) -> SearchWaiter {
    let (tx, rx) = mpsc::channel();
    let early = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.ws");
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

/// Starts the background `Front::Beamable` LAN event/packet pump once.
pub fn ensure_pump() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        if let Err(err) = std::thread::Builder::new()
            .name("beamable-lan-pump".into())
            .spawn(pump_loop)
        {
            crate::log!("beamable: failed to spawn beamable-lan-pump thread: {err}");
        }
    });
}

fn pump_loop() {
    crate::net::subscribe(Front::Beamable);
    loop {
        let mut had_work = false;
        if let Some(lan) = crate::net::lan_if_started() {
            for ev in crate::net::take(Front::Beamable) {
                had_work = true;
                handle_lan_event(lan, ev);
            }
            while let Some(pkt) = lan.receive_where(None, |s| {
                s == INVITE_SOCK || s == CHAT_SOCK || s == SIG_SOCK
            }) {
                had_work = true;
                handle_lan_packet(&pkt.socket, &pkt.data);
            }
        }
        if !had_work {
            crate::net::wait_events(Front::Beamable, PUMP_POLL);
        }
    }
}

fn handle_lan_event(lan: &Lan, ev: Event) {
    match ev {
        Event::ChanRequest { peer, socket } => {
            if socket == INVITE_SOCK || socket == CHAT_SOCK || socket == SIG_SOCK {
                lan.accept(peer, &socket);
            }
        }
        Event::SearchDone { search, results } => {
            let waiter = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.ws");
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
            social::on_lan_peer_presence(gamer_tag_of(peer_id), true);
        }
        Event::PeerLeft(peer_id) => {
            social::on_lan_peer_presence(gamer_tag_of(peer_id), false);
        }
        Event::LobbyUpdated { lobby: lobby_id } => {
            if let Some(lobby) = lan.lobby(&lobby_id) {
                if let Some(lid) = lobby.attrs.iter().find(|a| a.key == "beam_lobby_id") {
                    if let peerparty_core::Value::Str(id) = &lid.value {
                        let payload = Json::obj(vec![
                            ("Event", Json::str("DataChanged")),
                            ("Id", Json::str(id)),
                        ])
                        .to_string();
                        broadcast_notification("lobby.update", &payload);
                    }
                } else if let Some(pid) = lobby.attrs.iter().find(|a| a.key == "beam_party_id")
                    && let peerparty_core::Value::Str(id) = &pid.value
                {
                    let payload = Json::obj(vec![
                        ("Event", Json::str("PartyUpdated")),
                        ("Id", Json::str(id)),
                    ])
                    .to_string();
                    broadcast_notification("party.update", &payload);
                }
            }
        }
        _ => {}
    }
}

fn handle_lan_packet(sock: &str, data: &[u8]) {
    if sock == INVITE_SOCK {
        social::on_lan_party_invite(data);
    } else if sock == CHAT_SOCK
        && let Ok(text) = std::str::from_utf8(data)
    {
        broadcast_notification("chat.message", text);
    } else if sock == SIG_SOCK
        && let Ok(text) = std::str::from_utf8(data)
        && let Some(j) = Json::parse(text)
        && let Some(ctx) = j.get_str("context")
    {
        let msg = j.get_str("messageFull").unwrap_or("{}");
        broadcast_notification(ctx, msg);
    }
}

fn drain_outgoing<S: Write>(tls: &mut S, rx: &Receiver<Arc<str>>) -> bool {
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

fn handshake_response(req: &Request) -> Option<String> {
    let ws_key = req.header("sec-websocket-key")?;
    let accept = accept_key(ws_key);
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

/// Upgrades a WebSocket stream to a Beamable notification connection.
pub fn serve_stream<S: Read + Write>(mut tls: S, req: &Request, initial: Vec<u8>) {
    ensure_pump();

    let Some(handshake) = handshake_response(req) else {
        let _ = tls.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n");
        let _ = tls.flush();
        return;
    };
    if tls.write_all(handshake.as_bytes()).is_err() || tls.flush().is_err() {
        return;
    }

    let conn_id = next_conn_id();
    let (tx, rx) = mpsc::channel::<Arc<str>>();

    let registered = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.ws");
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
                    && text.trim().eq_ignore_ascii_case("ping")
                {
                    let _ = tx.send(Arc::from("pong"));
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
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(_) => break,
        }
    }

    lock_ordered(state(), LockLevel::SdkState, "beamable.ws")
        .sockets
        .remove(&conn_id);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_beamable_notification_envelope() {
        let frame = format_notification("lobby.update", r#"{"Event":"LobbyCreated","Id":"123"}"#);
        let j = Json::parse(&frame).expect("valid json");
        assert_eq!(j.get_str("context"), Some("lobby.update"));
        assert_eq!(
            j.get_str("messageFull"),
            Some(r#"{"Event":"LobbyCreated","Id":"123"}"#)
        );
    }

    #[test]
    fn handshake_response_echoes_sec_websocket_protocol() {
        let mut req = Request {
            method: "GET".into(),
            path: "/connect".into(),
            headers: vec![
                (
                    "sec-websocket-key".into(),
                    "dGhlIHNhbXBsZSBub25jZQ==".into(),
                ),
                ("sec-websocket-protocol".into(), "beamable.v1, json".into()),
            ],
            body: Vec::new(),
        };
        let resp = handshake_response(&req).expect("handshake");
        assert!(resp.starts_with("HTTP/1.1 101 Switching Protocols\r\n"));
        assert!(resp.contains("Sec-WebSocket-Protocol: beamable.v1\r\n"));
        assert!(resp.ends_with("\r\n\r\n"));

        req.headers.pop();
        let resp_no_proto = handshake_response(&req).expect("handshake");
        assert!(!resp_no_proto.contains("Sec-WebSocket-Protocol"));
        assert!(resp_no_proto.ends_with("\r\n\r\n"));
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
            let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.ws");
            st.sockets.clear();
        }
        broadcast_notification("lobby.update", &"x".repeat(4096));
        broadcast_notification("lobby.update", "");
    }

    #[test]
    fn broadcast_notification_shares_arc_across_max_sockets_and_skips_dropped() {
        let _guard = broadcast_test_lock();
        let mut ids = Vec::with_capacity(MAX_SOCKETS);
        let mut rxs = Vec::with_capacity(MAX_SOCKETS);
        {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.ws");
            st.sockets.clear();
            for _ in 0..MAX_SOCKETS {
                let id = next_conn_id();
                let (tx, rx) = mpsc::channel();
                st.sockets.insert(id, tx);
                ids.push(id);
                rxs.push(rx);
            }
        }

        let body = "a".repeat(4096);
        let expected = format_notification("lobby.update", &body);
        broadcast_notification("lobby.update", &body);
        let mut first: Option<Arc<str>> = None;
        for rx in &rxs {
            let msg = rx.try_recv().expect("expected broadcast message");
            assert_eq!(&*msg, expected.as_str());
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
        let body2 = "b".repeat(4096);
        let expected2 = format_notification("lobby.update", &body2);
        broadcast_notification("lobby.update", &body2);
        let mut delivered = Vec::with_capacity(kept.len());
        for rx in &kept {
            let msg = rx.try_recv().expect("active socket should receive msg");
            assert_eq!(&*msg, expected2.as_str());
            delivered.push(msg);
        }
        if let Some(f) = delivered.first() {
            assert_eq!(Arc::strong_count(f), kept.len());
            assert!(delivered.iter().all(|m| Arc::ptr_eq(f, m)));
        }

        let mut st = lock_ordered(state(), LockLevel::SdkState, "beamable.ws");
        for id in ids {
            st.sockets.remove(&id);
        }
    }
}
