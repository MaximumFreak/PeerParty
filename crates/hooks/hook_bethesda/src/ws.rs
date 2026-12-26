//! Bethesda.net notification WebSocket gateway (`/notification/v1/system` and
//! `*-notification-websocket.bethesda.net`) and `Front::Bethesda` LAN event pump.

use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use crate::https::Request;
use crate::net::Front;
use crate::util::ws::{OP_CLOSE, OP_PING, OP_PONG, accept_key, frame, parse_frame};

const POLL: Duration = Duration::from_millis(25);
const PUMP_POLL: Duration = Duration::from_millis(50);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(30);
const MAX_FRAME_BYTES: usize = 1 << 20;
const MAX_CONTROL_PAYLOAD: usize = 125;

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

/// Builds the RFC 6455 `101 Switching Protocols` response for a WebSocket upgrade.
pub fn handshake_response(req: &Request) -> Option<Vec<u8>> {
    let key = req.header("sec-websocket-key")?;
    let accept = accept_key(key);
    let proto_hdr = req
        .header("sec-websocket-protocol")
        .and_then(|v| v.split(',').next())
        .map(str::trim)
        .filter(|p| !p.is_empty() && !p.contains(['\r', '\n']))
        .map(|p| format!("Sec-WebSocket-Protocol: {p}\r\n"))
        .unwrap_or_default();
    let head = format!(
        "HTTP/1.1 101 Switching Protocols\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Accept: {accept}\r\n\
         {proto_hdr}\r\n"
    );
    Some(head.into_bytes())
}

/// Starts the background `Front::Bethesda` LAN event pump once.
pub fn ensure_pump_started() {
    static PUMP: OnceLock<()> = OnceLock::new();
    PUMP.get_or_init(|| {
        if let Err(err) = std::thread::Builder::new()
            .name("bethesda-lan-pump".into())
            .spawn(pump_loop)
        {
            crate::log!("bethesda: failed to spawn bethesda-lan-pump thread: {err}");
        }
    });
}

fn pump_loop() {
    crate::net::subscribe(Front::Bethesda);
    loop {
        let mut had_work = false;
        if crate::net::lan_if_started().is_some() {
            for _ev in crate::net::take(Front::Bethesda) {
                had_work = true;
            }
        }
        if !had_work {
            crate::net::wait_events(Front::Bethesda, PUMP_POLL);
        }
    }
}

fn run_ws_loop<S: Read + Write>(
    mut stream: S,
    req: &Request,
    mut buf: Vec<u8>,
    set_timeout: impl Fn(&S, Option<Duration>),
) {
    ensure_pump_started();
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
        return;
    }
    let Some(resp) = handshake_response(req) else {
        return;
    };
    if stream.write_all(&resp).is_err() {
        return;
    }
    set_timeout(&stream, Some(POLL));

    let mut last_ping = Instant::now();
    let mut tmp = [0u8; 4096];

    loop {
        while let Some((_fin, op, payload, consumed)) = parse_frame(&buf) {
            buf.drain(..consumed);
            match op {
                OP_CLOSE => {
                    let _ = stream.write_all(&frame(OP_CLOSE, &[]));
                    return;
                }
                OP_PING => {
                    if payload.len() > MAX_CONTROL_PAYLOAD {
                        let _ = stream.write_all(&frame(OP_CLOSE, &[]));
                        return;
                    }
                    if stream.write_all(&frame(OP_PONG, &payload)).is_err() {
                        return;
                    }
                }
                OP_PONG => {}
                _ => {}
            }
        }

        if last_ping.elapsed() >= KEEPALIVE_INTERVAL {
            if stream.write_all(&frame(OP_PING, b"keepalive")).is_err() {
                return;
            }
            last_ping = Instant::now();
        }

        match stream.read(&mut tmp) {
            Ok(0) => return,
            Ok(n) => {
                if buf.len().saturating_add(n) > MAX_FRAME_BYTES {
                    return;
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(_) => return,
        }
    }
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
