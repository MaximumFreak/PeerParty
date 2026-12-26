//! Colyseus WebSocket room relay (`wss://<host>/<processId>/<roomId>?sessionId=...`)
//! and background `Front::Colyseus` LAN packet pump.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::OnceLock;
use std::sync::mpsc::{self, Sender};
use std::time::Duration;

use peerparty_core::Event;
use peerparty_core::sync::traced::Mutex;

use crate::https::Request;
use crate::net::Front;
use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::baas::{SearchHub, SearchWaiter};
use crate::util::ws;

use super::ROOM_SOCK;
use super::protocol::{self, ClientFrame};
use super::rooms;

/// Read poll interval so outbound relay frames are flushed promptly.
pub const POLL: Duration = Duration::from_millis(25);
/// Maximum incoming WebSocket frame / reassembled message payload (1 MiB).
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
}

fn searches() -> &'static SearchHub {
    static HUB: OnceLock<SearchHub> = OnceLock::new();
    HUB.get_or_init(|| {
        SearchHub::with_limits(
            "colyseus.ws.search",
            MAX_PENDING_SEARCHES,
            MAX_EARLY_SEARCHES,
            EARLY_SEARCH_TTL,
        )
    })
}

/// Registers a bounded one-shot waiter for `Event::SearchDone` on `search_id`.
pub fn register_search_waiter(search_id: u64) -> SearchWaiter {
    searches().register(search_id)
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
        let _ = lan.send(
            peer_id,
            ROOM_SOCK,
            0,
            &relayed,
            peerparty_core::SendOpts {
                reliable: true,
                allow_delayed: true,
                auto_accept: true,
            },
        );
    }
}

/// Starts the background `Front::Colyseus` LAN relay pump once.
pub fn ensure_pump() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        crate::net::subscribe(Front::Colyseus);
        if let Err(err) = std::thread::Builder::new()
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
                                searches().complete(search, results);
                            }
                            _ => {}
                        }
                    }
                    if let Some(lan) = crate::net::lan_if_started() {
                        while let Some(pkt) = lan.receive_where(None, |s| s == ROOM_SOCK) {
                            if let Some((room_id, frame)) = protocol::decode_lan_relay(&pkt.data)
                                && frame.len() <= MAX_WS_FRAME
                            {
                                broadcast_local(room_id, None, frame);
                            }
                        }
                    }
                    crate::net::wait_events(Front::Colyseus, Duration::from_millis(16));
                }
            })
        {
            crate::log!("colyseus: failed to spawn peerparty-colyseus-pump thread: {err}");
        }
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
    parts
        .last()
        .map(|s| protocol::percent_decode_path(s))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn write_http_error<S: Write>(stream: &mut S, status: &str, body: &str) {
    let resp = format!(
        "HTTP/1.1 {status}\r\n\
         Content-Type: application/json\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\r\n{}",
        body.len(),
        body
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

fn write_upgrade_response<S: Write>(stream: &mut S, req: &Request) -> bool {
    let Some(resp) = ws::handshake_response(req, true) else {
        return false;
    };
    stream.write_all(resp.as_bytes()).is_ok() && stream.flush().is_ok()
}

/// Serves an upgraded cleartext WebSocket connection for a Colyseus room.
pub fn serve_plain(stream: TcpStream, req: &Request, leftover: Vec<u8>) {
    let _ = stream.set_read_timeout(Some(POLL));
    serve_stream(stream, req, leftover);
}

/// Serves an upgraded Colyseus WebSocket room relay over any bidirectional stream.
pub fn serve_stream<S: Read + Write>(mut stream: S, req: &Request, leftover: Vec<u8>) {
    ensure_pump();

    if protocol::is_refused_path(&req.path) {
        let body = protocol::error_json(
            protocol::ERR_MATCHMAKE_UNAUTHORIZED,
            "store, billing, purchase, entitlement, and admin endpoints are disabled in local play",
        );
        write_http_error(&mut stream, "403 Forbidden", &body);
        return;
    }
    let Some(room_id) = parse_room_id(&req.path) else {
        let body = protocol::error_json(400, "missing room id");
        write_http_error(&mut stream, "400 Bad Request", &body);
        return;
    };
    if req.header("sec-websocket-key").is_none() {
        let body = protocol::error_json(400, "missing Sec-WebSocket-Key");
        write_http_error(&mut stream, "400 Bad Request", &body);
        return;
    }
    let at_capacity = {
        let st = lock_ordered(state(), LockLevel::SdkState, "colyseus.ws");
        st.clients.len() >= MAX_CLIENTS
    };
    if at_capacity {
        let body = protocol::error_json(503, "server client limit reached");
        write_http_error(&mut stream, "503 Service Unavailable", &body);
        return;
    }

    let req_session_id = parse_query_param(&req.path, "sessionId").unwrap_or_default();
    let token = parse_query_param(&req.path, "reconnectionToken");

    if !write_upgrade_response(&mut stream, req) {
        return;
    }

    let Some((session_id, reconnection_token)) =
        rooms::claim_ws_seat(&room_id, &req_session_id, token.as_deref())
    else {
        let err = ws::frame(
            ws::OP_BINARY,
            &protocol::encode_error(protocol::ERR_MATCHMAKE_UNAUTHORIZED, "invalid seat"),
        );
        let _ = stream.write_all(&err);
        let _ = stream.write_all(&ws::frame(ws::OP_CLOSE, &[]));
        let _ = stream.flush();
        return;
    };

    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let conn_id = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "colyseus.ws");
        if st.clients.len() >= MAX_CLIENTS {
            drop(st);
            rooms::release_ws_seat(&room_id, &session_id, false);
            let err = ws::frame(
                ws::OP_BINARY,
                &protocol::encode_error(503, "server client limit reached"),
            );
            let _ = stream.write_all(&err);
            let _ = stream.write_all(&ws::frame(ws::OP_CLOSE, &[]));
            let _ = stream.flush();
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
    if stream
        .write_all(&ws::frame(ws::OP_BINARY, &join_frame))
        .is_err()
        || stream.flush().is_err()
    {
        cleanup_conn(conn_id, &room_id, &session_id, false);
        return;
    }

    let mut consented = false;
    ws::serve_frames(
        &mut stream,
        leftover,
        &rx,
        MAX_WS_FRAME,
        |s, outbound| s.write_all(&outbound).is_ok() && s.flush().is_ok(),
        |s, op, data| {
            if op == ws::OP_BINARY {
                match protocol::parse_client_frame(data) {
                    Some(ClientFrame::LeaveRoom) => {
                        let _ =
                            s.write_all(&ws::frame(ws::OP_BINARY, &protocol::encode_leave_room()));
                        let _ = s.flush();
                        consented = true;
                        return ws::FrameAction::Stop;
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
                }
            }
            ws::FrameAction::Continue
        },
    );

    cleanup_conn(conn_id, &room_id, &session_id, consented);
}

fn cleanup_conn(conn_id: u64, room_id: &str, session_id: &str, consented: bool) {
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "colyseus.ws");
        st.clients.retain(|c| c.conn_id != conn_id);
    }
    if !session_id.is_empty() {
        rooms::release_ws_seat(room_id, session_id, consented);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{self, Cursor};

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
                ("Host".into(), "demo.colyseus.cloud".into()),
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
    fn handshake_response_echoes_sec_websocket_protocol() {
        let mut req = ws_request("/local/proto_room");
        req.headers
            .push(("Sec-WebSocket-Protocol".into(), "binary, json".into()));
        let resp = ws::handshake_response(&req, true).expect("handshake");
        assert!(resp.starts_with("HTTP/1.1 101 Switching Protocols\r\n"));
        assert!(resp.contains("Sec-WebSocket-Protocol: binary\r\n"));
        assert!(resp.ends_with("\r\n\r\n"));

        req.headers.pop();
        let resp_no_proto = ws::handshake_response(&req, true).expect("handshake");
        assert!(!resp_no_proto.contains("Sec-WebSocket-Protocol"));
        assert!(resp_no_proto.ends_with("\r\n\r\n"));
    }

    #[test]
    fn refuses_commerce_and_admin_paths_with_http_403() {
        let mut stream = MockStream::new(Vec::new());
        let req = ws_request("/%2573tore/ws");
        serve_stream(&mut stream, &req, Vec::new());
        let resp = String::from_utf8_lossy(&stream.written);
        assert!(resp.starts_with("HTTP/1.1 403 Forbidden"));
        assert!(resp.contains("4215"));
    }

    #[test]
    fn rejects_missing_websocket_key_with_http_400() {
        let mut stream = MockStream::new(Vec::new());
        let req = Request {
            method: "GET".into(),
            path: "/local/room_bad_key".into(),
            headers: vec![("Host".into(), "demo.colyseus.cloud".into())],
            body: Vec::new(),
        };
        serve_stream(&mut stream, &req, Vec::new());
        let resp = String::from_utf8_lossy(&stream.written);
        assert!(resp.starts_with("HTTP/1.1 400 Bad Request"));
    }

    #[test]
    fn reassembles_fragmented_binary_frames_and_handles_leave_room() {
        let room_id = "frag_test_room_932";
        let (peer_tx, peer_rx) = mpsc::channel::<Vec<u8>>();
        let peer_conn_id = {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "colyseus.ws");
            st.next_conn_id = st.next_conn_id.saturating_add(1);
            let id = st.next_conn_id;
            st.clients.push(WsClient {
                conn_id: id,
                room_id: room_id.to_string(),
                tx: peer_tx,
            });
            id
        };

        let full_msg = [protocol::ROOM_DATA, 0xA4, b'p', b'i', b'n', b'g', 0x42];
        let initial = client_frame(false, ws::OP_BINARY, &full_msg[..3]);
        let mut incoming = client_frame(true, 0, &full_msg[3..]);
        incoming.extend_from_slice(&client_frame(true, ws::OP_BINARY, &[protocol::LEAVE_ROOM]));

        let mut stream = MockStream::new(incoming);
        let req = ws_request(&format!("/local/{room_id}"));
        serve_stream(&mut stream, &req, initial);

        // Clean up our synthetic peer listener.
        {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "colyseus.ws");
            st.clients.retain(|c| c.conn_id != peer_conn_id);
        }

        // Verify peer received the full reassembled ROOM_DATA frame.
        let relayed = peer_rx.try_recv().expect("peer received reassembled frame");
        let (fin, op, payload, _) = ws::parse_frame(&relayed).expect("valid ws frame");
        assert!(fin);
        assert_eq!(op, ws::OP_BINARY);
        assert_eq!(payload, full_msg);

        // Verify server sent 101 + JOIN_ROOM + LEAVE_ROOM ack.
        let sep = b"\r\n\r\n";
        let head_end = stream
            .written
            .windows(sep.len())
            .position(|w| w == sep)
            .map(|p| p + sep.len())
            .unwrap_or(0);
        let head = String::from_utf8_lossy(&stream.written[..head_end]);
        assert!(head.starts_with("HTTP/1.1 101 Switching Protocols"));

        let rest = &stream.written[head_end..];
        let (_, op1, p1, used1) = ws::parse_frame(rest).expect("JOIN_ROOM frame");
        assert_eq!(op1, ws::OP_BINARY);
        assert_eq!(p1.first().copied(), Some(protocol::JOIN_ROOM));

        let (_, op2, p2, _) = ws::parse_frame(&rest[used1..]).expect("LEAVE_ROOM ack");
        assert_eq!(op2, ws::OP_BINARY);
        assert_eq!(p2, vec![protocol::LEAVE_ROOM]);
    }
}
