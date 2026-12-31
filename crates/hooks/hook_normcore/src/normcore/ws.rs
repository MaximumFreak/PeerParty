//! Normcore Matcher WebSocket gateway (`wss://<host>/...`).

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use crate::https::Request;
use crate::util::ws::{
    FrameAction, OP_BINARY, OP_CLOSE, OP_TEXT, frame, handshake_response, serve_frames,
    write_text_frame,
};

use super::hub::{self, MESSAGE_MAX};
use super::matcher::{error_json, handle_matcher_message, is_commerce_or_billing_path};

pub use super::hub::{broadcast, ensure_pump, register_search_waiter};

/// Read-timeout polling interval for Normcore Matcher WebSocket connections.
pub const POLL: Duration = Duration::from_millis(25);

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
        crate::util::http::write_http_error(&mut stream, "403 Forbidden", &body);
        return;
    }

    let Some(handshake) = handshake_response(req, false) else {
        crate::util::http::write_http_error(
            &mut stream,
            "400 Bad Request",
            r#"{"error":"bad request"}"#,
        );
        return;
    };
    let host = req
        .header("host")
        .unwrap_or("normcore-matcher.normcore.io")
        .to_string();
    if stream.write_all(handshake.as_bytes()).is_err() || stream.flush().is_err() {
        return;
    }
    crate::log!("normcore ws: upgraded ({host}{})", req.path);

    let Some((conn_id, _, rx)) = hub::register_socket() else {
        let _ = stream.write_all(&frame(OP_CLOSE, &1013u16.to_be_bytes()));
        let _ = stream.flush();
        return;
    };

    serve_frames(
        &mut stream,
        initial,
        &rx,
        MESSAGE_MAX,
        |s, msg| write_text_frame(s, &msg),
        |s, op, data| {
            if (op == OP_TEXT || op == OP_BINARY)
                && let Ok(text) = std::str::from_utf8(data)
                && let Some(reply) = handle_matcher_message(text, &host)
                && !write_text_frame(s, &reply)
            {
                return FrameAction::Stop;
            }
            FrameAction::Continue
        },
    );

    hub::remove_socket(conn_id);
}

#[cfg(test)]
mod tests {
    use super::hub::{MAX_SOCKETS, OUT_QUEUE_CAP};
    use super::*;
    use crate::util::json::Json;
    use crate::util::ws::{DuplexMock, WsSocketRegistry, parse_frame};
    use std::sync::{Arc, mpsc};

    fn mock_stream(incoming: Vec<u8>) -> DuplexMock {
        DuplexMock {
            read_buf: std::io::Cursor::new(incoming),
            written: Vec::new(),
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
        let mut stream = mock_stream(Vec::new());
        let req = ws_request("/v1/billing/ws");
        serve_stream(&mut stream, &req, Vec::new());
        let resp = String::from_utf8_lossy(&stream.written);
        assert!(resp.starts_with("HTTP/1.1 403 Forbidden"));
        assert!(resp.contains("ERR_COMMERCE_REFUSED"));
    }

    #[test]
    fn processes_pipelined_initial_and_fragmented_ws_frames() {
        let msg = br#"{"requestGUID":"frag-1","action":"GetRegionsList"}"#;
        let split = msg.len() / 2;
        let initial = client_frame(false, OP_TEXT, &msg[..split]);
        let mut incoming = client_frame(true, 0, &msg[split..]);
        incoming.extend_from_slice(&client_frame(true, OP_CLOSE, &[]));

        let mut stream = mock_stream(incoming);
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

    #[test]
    fn broadcast_delivers_large_bursts_to_max_sockets_via_shared_arc() {
        let reg = WsSocketRegistry::<Arc<str>>::new("normcore.ws.test", MAX_SOCKETS, OUT_QUEUE_CAP);
        let mut rxs = Vec::with_capacity(MAX_SOCKETS);
        for _ in 0..MAX_SOCKETS {
            let (_id, _tx, rx) = reg.register().expect("under MAX_SOCKETS");
            rxs.push(rx);
        }
        assert!(reg.register().is_none(), "must reject at MAX_SOCKETS");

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
                assert_eq!(reg.broadcast_pruning_counting_full(payload), 0);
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
    }

    #[test]
    fn broadcast_handles_dropped_clients_without_affecting_active_sockets() {
        let total = 8usize;
        let reg = WsSocketRegistry::<Arc<str>>::new("normcore.ws.test", MAX_SOCKETS, OUT_QUEUE_CAP);
        let mut active_rxs = Vec::with_capacity(total / 2);
        for idx in 0..total {
            let (_id, _tx, rx) = reg.register().expect("under MAX_SOCKETS");
            if idx % 2 == 0 {
                active_rxs.push(rx);
            } else {
                drop(rx);
            }
        }

        let payloads = ["c".repeat(4096), "d".repeat(65_536)];
        for payload in &payloads {
            assert_eq!(reg.broadcast_pruning_counting_full(payload), 0);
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

        // Verify serve_frames drains shared Arc<str> payloads verbatim.
        let (tx, rx) = mpsc::channel::<Arc<str>>();
        let expected = "e".repeat(4096);
        tx.send(Arc::from(expected.as_str()))
            .expect("send to local rx");
        let mut stream = mock_stream(Vec::new());
        serve_frames(
            &mut stream,
            Vec::new(),
            &rx,
            MESSAGE_MAX,
            |s, msg| write_text_frame(s, &msg),
            |_, _, _| FrameAction::Continue,
        );
        let (fin, op, frame_payload, _) =
            parse_frame(&stream.written).expect("expected text ws frame");
        assert!(fin);
        assert_eq!(op, OP_TEXT);
        assert_eq!(frame_payload, expected.as_bytes());
    }
}
