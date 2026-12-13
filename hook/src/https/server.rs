//! HTTP/1.1 over the TLS stream: the games' SDKs POST JSON and keep the connection.
//! Each request goes to the service its Host header names (`super::service_for`: Unity
//! Gaming Services', Demonware's sign-in, Xbox Live's friends hosts, Photon's `wss://`
//! servers, else PlayFab's API), and a WebSocket upgrade to a service that has one
//! (Unity's Wire, Photon) takes the connection over.

use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use super::tls::TlsStream;
use crate::log;
pub use crate::util::http::Request;
use crate::util::http::{Dechunk, find, reason};

thread_local! {
    /// Headers the service asked for on the answer it is building.
    static EXTRA: std::cell::RefCell<Vec<(String, String)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Adds a header to the answer the calling service is building (`handle` returns only a
/// status and a body). Call it from `handle`; it is dropped once the answer is sent.
pub fn add_header(name: &str, value: &str) {
    // A line break in either would split the head.
    if !value.contains(['\r', '\n']) && !name.contains(['\r', '\n', ':']) {
        EXTRA.with(|e| e.borrow_mut().push((name.to_string(), value.to_string())));
    }
}

pub fn serve(conn: TcpStream) {
    let _ = conn.set_read_timeout(Some(Duration::from_secs(120)));
    let _ = conn.set_nodelay(true);
    let mut tls = match TlsStream::accept(conn) {
        Ok(t) => t,
        Err(e) => {
            log!("https tls handshake failed: {e}");
            return;
        }
    };
    let mut pending = Vec::new();
    loop {
        let req = match read_request(&mut tls, &mut pending) {
            Ok(Some(r)) => r,
            Ok(None) => return,
            Err(e) => {
                // The game closing its connection (quitting) isn't news, and neither is a
                // kept-alive connection the game left idle past the read timeout.
                if !matches!(
                    e.kind(),
                    io::ErrorKind::UnexpectedEof
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::WouldBlock
                ) {
                    log!("https connection ended: {e}");
                }
                return;
            }
        };
        let close = req
            .header("Connection")
            .is_some_and(|v| v.eq_ignore_ascii_case("close"));
        let service = super::service_for(req.header("Host"));
        if let Some(upgrade) = service.upgrade
            && req
                .header("Upgrade")
                .is_some_and(|v| v.eq_ignore_ascii_case("websocket"))
        {
            upgrade(tls, &req, pending);
            return;
        }
        EXTRA.with(|e| e.borrow_mut().clear());
        let (status, body) = (service.handle)(&req);
        let extra: String = EXTRA.with(|e| {
            e.borrow_mut()
                .drain(..)
                .map(|(k, v)| format!("{k}: {v}\r\n"))
                .collect()
        });
        let head = format!(
            "HTTP/1.1 {status} {}\r\n{extra}{}Content-Length: {}\r\nX-RequestId: peerparty\r\n{}\r\n",
            reason(status),
            if status == 204 {
                ""
            } else {
                "Content-Type: application/json; charset=utf-8\r\n"
            },
            body.len(),
            if close { "Connection: close\r\n" } else { "" }
        );
        let mut out = head.into_bytes();
        out.extend_from_slice(body.as_bytes());
        if tls.write_all(&out).is_err() || close {
            return;
        }
    }
}

/// The most a request's head and body may be. Only this PC's own programs reach this
/// service, but one of them sending without end shouldn't take the game's memory.
const MAX_HEAD: usize = 64 * 1024;
const MAX_BODY: usize = 16 << 20;

fn too_big() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "request too big")
}

/// Reads one request. `pending` holds bytes read past the previous one.
fn read_request(tls: &mut TlsStream, pending: &mut Vec<u8>) -> io::Result<Option<Request>> {
    let mut chunk = [0u8; 8192];
    let head_end = loop {
        if let Some(i) = find(pending, b"\r\n\r\n") {
            break i;
        }
        if pending.len() > MAX_HEAD {
            return Err(too_big());
        }
        let n = tls.read(&mut chunk)?;
        if n == 0 {
            return Ok(None);
        }
        pending.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&pending[..head_end]).to_string();
    pending.drain(..head_end + 4);
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("GET").to_ascii_uppercase();
    let path = parts.next().unwrap_or("/").to_string();
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect();
    let mut req = Request {
        method,
        path,
        headers,
        body: Vec::new(),
    };
    if req
        .header("Transfer-Encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"))
    {
        if req
            .header("Expect")
            .is_some_and(|v| v.eq_ignore_ascii_case("100-continue"))
            && pending.is_empty()
        {
            tls.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
        }
        req.body = read_chunked(tls, pending)?;
        return Ok(Some(req));
    }
    let len = parse_content_length(&req.headers)?;
    if len > MAX_BODY {
        return Err(too_big());
    }
    // .NET Framework asks before sending a POST body.
    if req
        .header("Expect")
        .is_some_and(|v| v.eq_ignore_ascii_case("100-continue"))
        && pending.len() < len
    {
        tls.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
    }
    while pending.len() < len {
        let n = tls.read(&mut chunk)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        pending.extend_from_slice(&chunk[..n]);
    }
    req.body = pending.drain(..len).collect();
    Ok(Some(req))
}

/// A chunked request body (RFC 9112 section 7.1; util/http.rs decodes it).
fn read_chunked(tls: &mut TlsStream, pending: &mut Vec<u8>) -> io::Result<Vec<u8>> {
    let mut chunk = [0u8; 8192];
    let mut body = Dechunk::new(MAX_BODY);
    while !body.feed(pending)? {
        if pending.len() > MAX_BODY + MAX_HEAD {
            return Err(too_big());
        }
        let n = tls.read(&mut chunk)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        pending.extend_from_slice(&chunk[..n]);
    }
    Ok(body.into_body())
}

/// Parses `Content-Length` strictly: rejects non-numeric values and conflicting duplicate
/// headers so malformed framing never leaves unread body bytes in `pending`.
fn parse_content_length(headers: &[(String, String)]) -> io::Result<usize> {
    let mut len: Option<usize> = None;
    for (k, v) in headers {
        if !k.eq_ignore_ascii_case("Content-Length") {
            continue;
        }
        if v.is_empty() || !v.bytes().all(|b| b.is_ascii_digit()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "bad Content-Length",
            ));
        }
        let parsed: usize = v
            .parse()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad Content-Length"))?;
        if let Some(prev) = len
            && prev != parsed
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "conflicting Content-Length",
            ));
        }
        len = Some(parsed);
    }
    Ok(len.unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_length_rejects_invalid_and_conflicting_values() {
        let hdrs = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
            pairs
                .iter()
                .map(|(k, v)| ((*k).into(), (*v).into()))
                .collect()
        };
        assert_eq!(parse_content_length(&hdrs(&[])).unwrap(), 0);
        assert_eq!(
            parse_content_length(&hdrs(&[("Content-Length", "42")])).unwrap(),
            42
        );
        assert_eq!(
            parse_content_length(&hdrs(&[("Content-Length", "42"), ("content-length", "42")]))
                .unwrap(),
            42
        );
        assert!(
            parse_content_length(&hdrs(&[("Content-Length", "42"), ("Content-Length", "7")]))
                .is_err()
        );
        assert!(parse_content_length(&hdrs(&[("Content-Length", "abc")])).is_err());
        assert!(parse_content_length(&hdrs(&[("Content-Length", "+5")])).is_err());
    }
}
