//! Real-time notification and messaging channel for Gearbox SHiFT
//! (`whisper.services.gearboxsoftware.com`, `chat.services.gearboxsoftware.com`).
//!
//! Handles both HTTP notification polling routes and RFC 6455 WebSocket upgrades.
//! Incoming WebSocket frames are bounded, redacted, and logged so field captures from
//! player machines reveal the exact real-time framing a title speaks while keeping the
//! socket alive cleanly (answering PING with PONG and basic JSON heartbeats).

use std::io::{self, Read, Write};
use std::time::Duration;

use crate::https::Request;
use crate::https::tls::TlsStream;
use crate::log;
use crate::util::json::Json;
use crate::util::ws::{
    OP_BINARY, OP_CLOSE, OP_PING, OP_PONG, OP_TEXT, accept_key, frame, parse_frame,
};

use super::Subdomain;
use super::trace;

/// Read timeout on an upgraded WebSocket so idle connections don't block forever.
const WS_READ_TIMEOUT: Duration = Duration::from_secs(30);
/// Maximum buffered bytes retained while assembling a client WebSocket frame.
const MAX_WS_BUF: usize = 128 * 1024;
/// Maximum payload length accepted for a single client WebSocket frame.
const MAX_WS_FRAME: usize = 64 * 1024;

/// Handles HTTP polling/notification requests on `whisper` / `chat` hosts.
pub fn handle_http(
    sub: Subdomain,
    _req: &Request,
    path: &str,
) -> Option<(&'static str, u16, String)> {
    let lower = path.to_ascii_lowercase();
    if matches!(sub, Subdomain::Whisper | Subdomain::Chat)
        || lower.contains("/whisper")
        || lower.contains("/notification")
        || lower.contains("/inbox")
        || lower.contains("/poll")
        || lower.contains("/subscribe")
        || lower.contains("/channel")
    {
        return Some((
            "whisper.http",
            200,
            Json::obj(vec![
                ("status", Json::str("ok")),
                ("events", Json::Arr(Vec::new())),
                ("notifications", Json::Arr(Vec::new())),
                ("messages", Json::Arr(Vec::new())),
            ])
            .to_string(),
        ));
    }
    None
}

/// Takes over an HTTPS connection requesting `Upgrade: websocket` on a SHiFT host.
pub fn serve(tls: TlsStream, req: &Request, pending: Vec<u8>) {
    let _ = tls.set_read_timeout(Some(WS_READ_TIMEOUT));
    serve_stream(tls, req, pending);
}

/// Generic RFC 6455 handler over any `Read + Write` stream (used by `serve` and unit tests).
pub(crate) fn serve_stream<S: Read + Write>(mut stream: S, req: &Request, mut buf: Vec<u8>) {
    let host = req
        .header("Host")
        .unwrap_or("whisper.services.gearboxsoftware.com");
    let Some(key) = req.header("Sec-WebSocket-Key") else {
        let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n");
        log!("shift ws: missing Sec-WebSocket-Key for host={host}");
        return;
    };
    let proto = req
        .header("Sec-WebSocket-Protocol")
        .and_then(|p| p.split(',').next())
        .map(str::trim)
        .filter(|p| !p.is_empty() && !p.contains(['\r', '\n']));
    let accept = accept_key(key);
    let proto_hdr = proto
        .map(|p| format!("Sec-WebSocket-Protocol: {p}\r\n"))
        .unwrap_or_default();
    let reply = format!(
        "HTTP/1.1 101 Switching Protocols\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Accept: {accept}\r\n\
         {proto_hdr}\r\n"
    );
    if stream.write_all(reply.as_bytes()).is_err() {
        return;
    }
    log!(
        "shift ws: upgraded host={host} path={} proto={} hdrs=[{}]",
        trace::redact_path(&req.path),
        proto.unwrap_or("-"),
        trace::safe_headers(req)
    );

    let mut chunk = [0u8; 4096];
    let mut frames_seen: u32 = 0;
    loop {
        while let Some((_fin, opcode, payload, used)) = parse_frame(&buf) {
            buf.drain(..used);
            if payload.len() > MAX_WS_FRAME {
                log!(
                    "shift ws: closing oversized frame ({} bytes) host={host}",
                    payload.len()
                );
                let _ = stream.write_all(&frame(OP_CLOSE, &[]));
                return;
            }
            frames_seen = frames_seen.saturating_add(1);
            match opcode {
                OP_CLOSE => {
                    let _ = stream.write_all(&frame(OP_CLOSE, &[]));
                    log!("shift ws: closed by client host={host} frames={frames_seen}");
                    return;
                }
                OP_PING => {
                    if stream.write_all(&frame(OP_PONG, &payload)).is_err() {
                        return;
                    }
                }
                OP_PONG => {}
                OP_TEXT | OP_BINARY => {
                    let preview = trace::redact_body(&payload, trace::GAP_BODY_MAX);
                    let op_name = if opcode == OP_TEXT { "text" } else { "bin" };
                    crate::log::throttled_key(("shift ws rx", host, op_name), 8, |n| {
                        log!(
                            "shift ws rx host={host} op={op_name} len={} n={n} body={preview}",
                            payload.len()
                        );
                    });
                    if opcode == OP_TEXT
                        && let Some(pong) = maybe_json_reply(&payload)
                        && stream.write_all(&frame(OP_TEXT, pong.as_bytes())).is_err()
                    {
                        return;
                    }
                }
                _ => {}
            }
        }
        if buf.len() > MAX_WS_BUF {
            log!("shift ws: closing oversized buffer host={host}");
            let _ = stream.write_all(&frame(OP_CLOSE, &[]));
            return;
        }
        match stream.read(&mut chunk) {
            Ok(0) => return,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(_) => return,
        }
    }
}

/// Answers minimal JSON ping/heartbeat frames so keepalive loops don't drop the socket.
pub(crate) fn maybe_json_reply(payload: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(payload).ok()?.trim();
    let val = Json::parse(text)?;
    let ty = val
        .get("type")
        .as_str()
        .or_else(|| val.get("action").as_str())
        .or_else(|| val.get("op").as_str())
        .unwrap_or_default();
    if ty.eq_ignore_ascii_case("ping") || ty.eq_ignore_ascii_case("heartbeat") {
        let mut fields = vec![("type", Json::str("pong")), ("status", Json::str("ok"))];
        if let Some(id) = val.get("id").as_str() {
            fields.push(("id", Json::str(id)));
        } else if let Some(id) = val.get("id").as_i64() {
            fields.push(("id", Json::int(id)));
        }
        return Some(Json::obj(fields).to_string());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    struct Duplex {
        rx: Cursor<Vec<u8>>,
        tx: Vec<u8>,
    }

    impl Read for Duplex {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.rx.read(buf)
        }
    }

    impl Write for Duplex {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.tx.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn masked_client_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
        let mask = [0x12, 0x34, 0x56, 0x78];
        let mut out = vec![0x80 | opcode, 0x80 | (payload.len() as u8)];
        out.extend_from_slice(&mask);
        for (i, &b) in payload.iter().enumerate() {
            out.push(b ^ mask[i % 4]);
        }
        out
    }

    #[test]
    fn websocket_upgrade_answers_ping_and_json_heartbeat() {
        let mut rx = Vec::new();
        rx.extend_from_slice(&masked_client_frame(OP_PING, b"hi"));
        rx.extend_from_slice(&masked_client_frame(OP_TEXT, br#"{"type":"ping","id":7}"#));
        rx.extend_from_slice(&masked_client_frame(OP_CLOSE, &[]));

        let req = Request {
            method: "GET".into(),
            path: "/v1/ws".into(),
            headers: vec![
                ("Host".into(), "whisper.services.gearboxsoftware.com".into()),
                ("Upgrade".into(), "websocket".into()),
                (
                    "Sec-WebSocket-Key".into(),
                    "dGhlIHNhbXBsZSBub25jZQ==".into(),
                ),
                ("Sec-WebSocket-Protocol".into(), "shift-v1, json".into()),
            ],
            body: Vec::new(),
        };
        let mut sock = Duplex {
            rx: Cursor::new(rx),
            tx: Vec::new(),
        };
        serve_stream(&mut sock, &req, Vec::new());

        let text = String::from_utf8_lossy(&sock.tx);
        assert!(text.starts_with("HTTP/1.1 101 Switching Protocols\r\n"));
        assert!(text.contains("Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n"));
        assert!(text.contains("Sec-WebSocket-Protocol: shift-v1\r\n"));
        let head_end = crate::util::http::find(&sock.tx, b"\r\n\r\n").expect("http head") + 4;
        let mut rest = &sock.tx[head_end..];
        let (_, op1, p1, n1) = parse_frame(rest).expect("pong frame");
        assert_eq!((op1, p1.as_slice()), (OP_PONG, b"hi".as_slice()));
        rest = &rest[n1..];
        let (_, op2, p2, n2) = parse_frame(rest).expect("json pong frame");
        assert_eq!(op2, OP_TEXT);
        let parsed = Json::parse(std::str::from_utf8(&p2).unwrap()).unwrap();
        assert_eq!(parsed.get("type").as_str(), Some("pong"));
        assert_eq!(parsed.get("id").as_i64(), Some(7));
        rest = &rest[n2..];
        let (_, op3, _, _) = parse_frame(rest).expect("close frame");
        assert_eq!(op3, OP_CLOSE);
    }
}
