//! Bethesda.net notification WebSocket gateway (`/notification/v1/system` and
//! `*-notification-websocket.bethesda.net`).

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use crate::https::Request;
use crate::util::ws::{FrameAction, KeepaliveConfig, OP_PING, frame, serve_frames_with_keepalive};

const POLL: Duration = Duration::from_millis(25);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(30);
const MAX_FRAME_BYTES: usize = 1 << 20;

/// Whether a request targets the Bethesda.net notification WebSocket endpoint.
#[cfg(test)]
pub fn is_ws_request(req: &Request) -> bool {
    let upgrade = req
        .header("upgrade")
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket"));
    let clean = req.path.split('?').next().unwrap_or(&req.path);
    let host = req.header("host").unwrap_or("");
    upgrade
        && (clean == "/notification/v1/system" || super::sdk_config::is_notification_ws_host(host))
}

fn run_ws_loop<S: Read + Write>(
    mut stream: S,
    req: &Request,
    buf: Vec<u8>,
    set_timeout: impl Fn(&S, Option<Duration>),
) {
    if super::auth::is_refused_path(&req.path) {
        let (_, body) = super::auth::commerce_unavailable();
        let body_str = body.to_string();
        let resp = format!(
            "HTTP/1.1 503 Service Unavailable\r\n\
             Content-Type: application/json; charset=utf-8\r\n\
             Content-Length: {}\r\n\
             Connection: close\r\n\r\n\
             {body_str}",
            body_str.len()
        );
        let _ = stream.write_all(resp.as_bytes());
        return;
    }
    if buf.len() > MAX_FRAME_BYTES {
        let resp =
            "HTTP/1.1 413 Payload Too Large\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let _ = stream.write_all(resp.as_bytes());
        return;
    }
    let Some(resp) = crate::util::ws::handshake_response(req, true).map(String::into_bytes) else {
        return;
    };
    if stream.write_all(&resp).is_err() || stream.flush().is_err() {
        return;
    }
    set_timeout(&stream, Some(POLL));

    let (_tx, rx) = std::sync::mpsc::channel::<()>();
    let keepalive = KeepaliveConfig {
        interval: KEEPALIVE_INTERVAL,
        max_silence: None,
    };
    serve_frames_with_keepalive(
        &mut stream,
        buf,
        &rx,
        MAX_FRAME_BYTES,
        Some(keepalive),
        |_, ()| true,
        |_, _, _| FrameAction::Continue,
        |s| {
            if s.write_all(&frame(OP_PING, b"keepalive")).is_err() || s.flush().is_err() {
                FrameAction::Stop
            } else {
                FrameAction::Continue
            }
        },
    );
}

/// Upgrades a TLS stream to a Bethesda.net notification WebSocket connection.
pub fn serve_stream<S: Read + Write>(
    stream: S,
    req: &Request,
    pending: Vec<u8>,
    set_timeout: impl Fn(&S, Option<Duration>),
) {
    run_ws_loop(stream, req, pending, set_timeout);
}

/// Upgrades a cleartext stream to a Bethesda.net notification WebSocket connection.
pub fn serve_plain(conn: TcpStream, req: &Request, pending: Vec<u8>) {
    run_ws_loop(conn, req, pending, |s, d| {
        let _ = s.set_read_timeout(d);
    });
}
