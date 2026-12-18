//! Colyseus WebSocket room relay (`wss://<host>/<processId>/<roomId>?sessionId=...`)
//! and background `Front::Colyseus` LAN packet pump.

use std::collections::HashMap;
use std::io::Write;
use std::sync::OnceLock;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Event, Lobby};

use crate::https::Request;
use crate::https::tls::TlsStream;
use crate::net::Front;
use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::ws;

use super::ROOM_SOCK;
use super::protocol::{self, ClientFrame};
use super::rooms;

/// Maximum incoming WebSocket frame payload (1 MiB).
const MAX_WS_FRAME: usize = 1024 * 1024;
/// Maximum number of concurrent local WebSocket room connections.
const MAX_CLIENTS: usize = 64;

struct WsClient {
    conn_id: u64,
    room_id: String,
    tx: Sender<Vec<u8>>,
}

const MAX_PENDING_SEARCHES: usize = 64;
const MAX_EARLY_SEARCHES: usize = 32;
const EARLY_SEARCH_TTL: Duration = Duration::from_secs(5);

#[derive(Default)]
struct WsState {
    next_conn_id: u64,
    clients: Vec<WsClient>,
    search_waiters: HashMap<u64, Sender<Vec<Lobby>>>,
    early_searches: HashMap<u64, (Instant, Vec<Lobby>)>,
}

/// RAII guard for a pending `Event::SearchDone` waiter.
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
        let mut st = lock_ordered(state(), LockLevel::SdkState, "colyseus.ws");
        st.search_waiters.remove(&self.search_id);
    }
}

/// Registers a bounded one-shot waiter for `Event::SearchDone` on `search_id`.
pub fn register_search_waiter(search_id: u64) -> SearchWaiter {
    let (tx, rx) = mpsc::channel();
    let early = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "colyseus.ws");
        let now = Instant::now();
        st.early_searches
            .retain(|_, (ts, _)| now.saturating_duration_since(*ts) < EARLY_SEARCH_TTL);
        if let Some((_, results)) = st.early_searches.remove(&search_id) {
            Some(results)
        } else {
            if st.search_waiters.len() >= MAX_PENDING_SEARCHES
                && let Some(&oldest) = st.search_waiters.keys().next()
            {
                st.search_waiters.remove(&oldest);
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

fn state() -> &'static Mutex<WsState> {
    static STATE: OnceLock<Mutex<WsState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("colyseus.ws", WsState::default()))
}

fn broadcast_local(room_id: &str, exclude_conn: Option<u64>, payload: &[u8]) {
    let frame = ws::frame(ws::OP_BINARY, payload);
    let mut st = lock_ordered(state(), LockLevel::SdkState, "colyseus.ws");
    st.clients.retain(|c| {
        if c.room_id != room_id || exclude_conn == Some(c.conn_id) {
            return true;
        }
        c.tx.send(frame.clone()).is_ok()
    });
}

fn broadcast_lan(room_id: &str, payload: &[u8]) {
    let Some(lan) = crate::net::lan_if_started() else {
        return;
    };
    let relayed = protocol::encode_lan_relay(room_id, payload);
    let me = lan.me();
    for (peer_id, _) in lan.peers() {
        if peer_id == me {
            continue;
        }
        let _ = lan.send(peer_id, ROOM_SOCK, 0, &relayed, true, true, true);
    }
}

/// Starts the background `Front::Colyseus` LAN relay pump once.
pub fn ensure_pump() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        crate::net::subscribe(Front::Colyseus);
        let _ = std::thread::Builder::new()
            .name("peerparty-colyseus-pump".into())
            .spawn(|| {
                loop {
                    for ev in crate::net::take(Front::Colyseus) {
                        match ev {
                            Event::ChanRequest { peer, socket } => {
                                if socket == ROOM_SOCK
                                    && let Some(lan) = crate::net::lan_if_started()
                                {
                                    lan.accept(peer, &socket);
                                }
                            }
                            Event::SearchDone { search, results } => {
                                let deliver = {
                                    let mut st =
                                        lock_ordered(state(), LockLevel::SdkState, "colyseus.ws");
                                    if let Some(tx) = st.search_waiters.remove(&search) {
                                        Some((tx, results))
                                    } else {
                                        if st.early_searches.len() >= MAX_EARLY_SEARCHES
                                            && let Some(&oldest) = st.early_searches.keys().next()
                                        {
                                            st.early_searches.remove(&oldest);
                                        }
                                        st.early_searches.insert(search, (Instant::now(), results));
                                        None
                                    }
                                };
                                if let Some((tx, results)) = deliver {
                                    let _ = tx.send(results);
                                }
                            }
                            _ => {}
                        }
                    }
                    if let Some(lan) = crate::net::lan_if_started() {
                        while let Some(pkt) = lan.receive_where(None, |s| s == ROOM_SOCK) {
                            if let Some((room_id, frame)) = protocol::decode_lan_relay(&pkt.data) {
                                broadcast_local(room_id, None, frame);
                            }
                        }
                    }
                    std::thread::sleep(Duration::from_millis(16));
                }
            });
    });
}

fn parse_query_param(raw_path: &str, key: &str) -> Option<String> {
    let (_, q) = raw_path.split_once('?')?;
    for part in q.split('&') {
        if let Some((k, v)) = part.split_once('=')
            && k.eq_ignore_ascii_case(key)
        {
            return Some(protocol::percent_decode(v));
        }
    }
    None
}

fn parse_room_id(raw_path: &str) -> Option<String> {
    let clean = raw_path.split('?').next().unwrap_or(raw_path);
    let parts: Vec<&str> = clean.split('/').filter(|s| !s.is_empty()).collect();
    parts.last().map(|s| protocol::percent_decode(s))
}

fn write_upgrade_response(stream: &mut TlsStream, req: &Request) -> bool {
    let Some(key) = req.header("sec-websocket-key") else {
        return false;
    };
    let accept = ws::accept_key(key);
    let resp = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
    );
    stream.write_all(resp.as_bytes()).is_ok()
}

/// Serves an upgraded TLS WebSocket connection for a Colyseus room.
pub fn serve_tls(mut stream: TlsStream, req: &Request, leftover: Vec<u8>) {
    ensure_pump();

    if protocol::is_refused_path(&req.path) {
        return;
    }
    let Some(room_id) = parse_room_id(&req.path) else {
        return;
    };
    let session_id = parse_query_param(&req.path, "sessionId").unwrap_or_default();
    let token = parse_query_param(&req.path, "reconnectionToken");

    if !write_upgrade_response(&mut stream, req) {
        return;
    }

    let Some(reconnection_token) = rooms::claim_ws_seat(&room_id, &session_id, token.as_deref())
    else {
        let err = ws::frame(
            ws::OP_BINARY,
            &protocol::encode_error(protocol::ERR_MATCHMAKE_UNAUTHORIZED, "invalid seat"),
        );
        let _ = stream.write_all(&err);
        let _ = stream.write_all(&ws::frame(ws::OP_CLOSE, &[]));
        return;
    };

    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let conn_id = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "colyseus.ws");
        if st.clients.len() >= MAX_CLIENTS {
            return;
        }
        st.next_conn_id = st.next_conn_id.saturating_add(1);
        let id = st.next_conn_id;
        st.clients.push(WsClient {
            conn_id: id,
            room_id: room_id.clone(),
            tx: tx.clone(),
        });
        id
    };

    // Send JOIN_ROOM frame immediately on connection.
    let join_frame = protocol::encode_join_room(&reconnection_token, "none");
    let _ = stream.write_all(&ws::frame(ws::OP_BINARY, &join_frame));

    let mut buf = leftover;
    loop {
        while let Ok(outbound) = rx.try_recv() {
            if stream.write_all(&outbound).is_err() {
                cleanup_conn(conn_id, &room_id, &session_id);
                return;
            }
        }

        while let Some((_fin, op, payload, used)) = ws::parse_frame(&buf) {
            buf.drain(..used);
            match op {
                ws::OP_CLOSE => {
                    let _ = stream.write_all(&ws::frame(ws::OP_CLOSE, &[]));
                    cleanup_conn(conn_id, &room_id, &session_id);
                    return;
                }
                ws::OP_PING => {
                    let _ = stream.write_all(&ws::frame(ws::OP_PONG, &payload));
                }
                ws::OP_BINARY => match protocol::parse_client_frame(&payload) {
                    Some(ClientFrame::LeaveRoom) => {
                        let _ = stream
                            .write_all(&ws::frame(ws::OP_BINARY, &protocol::encode_leave_room()));
                        cleanup_conn(conn_id, &room_id, &session_id);
                        return;
                    }
                    Some(
                        ClientFrame::RoomData(raw)
                        | ClientFrame::RoomDataBytes(raw)
                        | ClientFrame::RoomState(raw)
                        | ClientFrame::RoomStatePatch(raw)
                        | ClientFrame::RoomDataSchema(raw),
                    ) => {
                        broadcast_local(&room_id, Some(conn_id), raw);
                        broadcast_lan(&room_id, raw);
                    }
                    Some(ClientFrame::JoinAck) | Some(ClientFrame::Unknown(_)) | None => {}
                },
                _ => {}
            }
        }

        if buf.len() > MAX_WS_FRAME {
            break;
        }
        let mut chunk = [0u8; 4096];
        match std::io::Read::read(&mut stream, &mut chunk) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(ref e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                continue;
            }
            Err(_) => break,
        }
    }

    cleanup_conn(conn_id, &room_id, &session_id);
}

fn cleanup_conn(conn_id: u64, room_id: &str, session_id: &str) {
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "colyseus.ws");
        st.clients.retain(|c| c.conn_id != conn_id);
    }
    if !session_id.is_empty() {
        rooms::release_ws_seat(room_id, session_id);
    }
}
