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
#[cfg(test)]
use crate::util::http::HttpResponse;
pub(crate) use crate::util::http::Request;
use crate::util::http::{Dechunk, find, reason};

fn connection_closes(req: &Request) -> bool {
    req.headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("Connection"))
        .flat_map(|(_, v)| v.split(','))
        .any(|tok| tok.trim().eq_ignore_ascii_case("close"))
}

pub(crate) fn serve(conn: TcpStream) {
    let _ = conn.set_read_timeout(Some(Duration::from_secs(120)));
    let _ = conn.set_nodelay(true);
    let tls = match TlsStream::accept(conn) {
        Ok(t) => t,
        Err(e) => {
            log!("https tls handshake failed: {e}");
            return;
        }
    };
    serve_loop(tls, "https", |service, stream, req, pending| {
        if let Some(upgrade) = service.upgrade {
            upgrade(Box::new(stream), req, pending);
            None
        } else {
            Some((stream, pending))
        }
    });
}

/// Serves plain HTTP/1.1 requests (and cleartext WebSocket upgrades for services that
/// support them, e.g. Nakama on port 80 or 7350) on this process's loopback address.
pub(crate) fn serve_plain(conn: TcpStream) {
    let _ = conn.set_read_timeout(Some(Duration::from_secs(120)));
    let _ = conn.set_nodelay(true);
    serve_loop(conn, "http", |service, stream, req, pending| {
        if let Some(upgrade) = service.plain_upgrade {
            upgrade(stream, req, pending);
            None
        } else {
            Some((stream, pending))
        }
    });
}

fn serve_loop<S: Read + Write>(
    mut stream: S,
    scheme: &str,
    on_upgrade: impl Fn(&'static super::HttpsService, S, &Request, Vec<u8>) -> Option<(S, Vec<u8>)>,
) {
    let mut pending = Vec::new();
    loop {
        let Some(req) = next_request(&mut stream, &mut pending, scheme) else {
            return;
        };
        let close = connection_closes(&req);
        if let Some(raw_host) = req.header("Host")
            && (super::learn::is_rejected_probe(raw_host)
                || (super::learn::is_pending_probe(raw_host)
                    && super::learn::resolve_probe(raw_host, &req.path).is_none()))
        {
            let _ = stream.write_all(
                b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
            return;
        }
        let Some(service) = super::service_for(req.header("Host")) else {
            let _ = stream.write_all(
                b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
            return;
        };
        if req
            .header("Upgrade")
            .is_some_and(|v| v.eq_ignore_ascii_case("websocket"))
        {
            match on_upgrade(service, stream, &req, pending) {
                None => return,
                Some((returned, kept_pending)) => {
                    stream = returned;
                    pending = kept_pending;
                }
            }
        }
        if !dispatch_request(&mut stream, service, &req, close) {
            return;
        }
    }
}

/// Auto-detects TLS (`0x16` ClientHello) vs plain HTTP/1.1 on ports that can carry either
/// (such as Nakama's default port 7350).
pub(crate) fn serve_auto(conn: TcpStream) {
    let _ = conn.set_read_timeout(Some(Duration::from_secs(30)));
    let mut first = [0u8; 1];
    loop {
        match conn.peek(&mut first) {
            Ok(1) if first[0] == 0x16 => {
                serve(conn);
                return;
            }
            Ok(1) => {
                serve_plain(conn);
                return;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            _ => return,
        }
    }
}

fn next_request<S: Read + Write>(
    stream: &mut S,
    pending: &mut Vec<u8>,
    scheme: &str,
) -> Option<Request> {
    match read_request(stream, pending) {
        Ok(Some(r)) => Some(r),
        Ok(None) => None,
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
                log!("{scheme} connection ended: {e}");
            }
            None
        }
    }
}

fn dispatch_request<S: Write>(
    stream: &mut S,
    service: &'static super::HttpsService,
    req: &Request,
    close: bool,
) -> bool {
    let resp = (service.handle)(req);
    let status = resp.status;
    let bodiless_status = status == 204 || status == 304;
    let suppress_body = bodiless_status || req.method == "HEAD";
    let extra_cap: usize = resp
        .headers
        .iter()
        .map(|(k, v)| k.len() + v.len() + 4)
        .sum();
    let body_cap = if suppress_body { 0 } else { resp.body.len() };
    let mut out = Vec::with_capacity(96 + extra_cap + resp.content_type.len() + body_cap);
    let _ = write!(out, "HTTP/1.1 {status} {}\r\n", reason(status));
    for (k, v) in &resp.headers {
        out.extend_from_slice(k.as_bytes());
        out.extend_from_slice(b": ");
        out.extend_from_slice(v.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    if !resp.content_type.is_empty() && !bodiless_status {
        out.extend_from_slice(b"Content-Type: ");
        out.extend_from_slice(resp.content_type.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    if status != 204 {
        let _ = write!(out, "Content-Length: {}\r\n", resp.body.len());
    }
    out.extend_from_slice(b"X-RequestId: peerparty\r\n");
    if close {
        out.extend_from_slice(b"Connection: close\r\n");
    }
    out.extend_from_slice(b"\r\n");
    if !suppress_body {
        out.extend_from_slice(&resp.body);
    }
    stream.write_all(&out).is_ok() && !close
}

/// The most a request's head and body may be. Only this PC's own programs reach this
/// service, but one of them sending without end shouldn't take the game's memory.
const MAX_HEAD: usize = 64 * 1024;
const MAX_BODY: usize = 16 << 20;

fn too_big() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "request too big")
}

/// Reads one request. `pending` holds bytes read past the previous one.
fn read_request<S: Read + Write>(
    stream: &mut S,
    pending: &mut Vec<u8>,
) -> io::Result<Option<Request>> {
    let mut chunk = [0u8; 8192];
    let head_end = loop {
        if let Some(i) = find(pending, b"\r\n\r\n") {
            if i > MAX_HEAD {
                return Err(too_big());
            }
            break i;
        }
        if pending.len() > MAX_HEAD {
            return Err(too_big());
        }
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Ok(None);
        }
        pending.extend_from_slice(chunk.get(..n).unwrap_or(&chunk));
    };
    let (method, path, headers) = {
        let head = String::from_utf8_lossy(pending.get(..head_end).unwrap_or(pending));
        let mut lines = head.split("\r\n");
        let request_line = lines.next().unwrap_or_default();
        let mut parts = request_line.split_whitespace();
        let method = parts.next().unwrap_or("GET").to_ascii_uppercase();
        let path = parts.next().unwrap_or("/").to_string();
        let headers: Vec<(String, String)> = lines
            .filter_map(|l| l.split_once(':'))
            .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
            .collect();
        (method, path, headers)
    };
    pending.drain(..head_end + 4);
    let mut req = Request {
        method,
        path,
        headers,
        body: Vec::new(),
    };
    if transfer_encoding_chunked(&req.headers)? {
        if req
            .header("Expect")
            .is_some_and(|v| v.eq_ignore_ascii_case("100-continue"))
            && pending.is_empty()
        {
            stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
        }
        req.body = read_chunked(stream, pending)?;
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
        stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
    }
    while pending.len() < len {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        pending.extend_from_slice(chunk.get(..n).unwrap_or(&chunk));
    }
    req.body = take_prefix(pending, len);
    Ok(Some(req))
}

fn take_prefix(pending: &mut Vec<u8>, len: usize) -> Vec<u8> {
    if len == pending.len() {
        std::mem::take(pending)
    } else {
        pending.drain(..len).collect()
    }
}

/// A chunked request body (RFC 9112 section 7.1; util/http.rs decodes it).
fn read_chunked<S: Read>(stream: &mut S, pending: &mut Vec<u8>) -> io::Result<Vec<u8>> {
    let mut chunk = [0u8; 8192];
    let mut body = Dechunk::new(MAX_BODY);
    while !body.feed(pending)? {
        if pending.len() > MAX_BODY + MAX_HEAD {
            return Err(too_big());
        }
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        pending.extend_from_slice(chunk.get(..n).unwrap_or(&chunk));
    }
    Ok(body.into_body())
}

/// Parses `Transfer-Encoding` across all headers (RFC 9112 section 6.3): returns `Ok(true)`
/// when `chunked` is the final transfer-coding, `Ok(false)` when no `Transfer-Encoding`
/// header is present, and `Err` when `Transfer-Encoding` is present without `chunked` as
/// the final coding so keep-alive framing never falls through to `Content-Length: 0`.
fn transfer_encoding_chunked(headers: &[(String, String)]) -> io::Result<bool> {
    let mut saw_header = false;
    let mut last_token: Option<&str> = None;
    for (k, v) in headers {
        if !k.eq_ignore_ascii_case("Transfer-Encoding") {
            continue;
        }
        saw_header = true;
        for tok in v.split(',').map(str::trim).filter(|t| !t.is_empty()) {
            last_token = Some(tok);
        }
    }
    if !saw_header {
        return Ok(false);
    }
    if last_token.is_some_and(|t| t.eq_ignore_ascii_case("chunked")) {
        return Ok(true);
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "unsupported Transfer-Encoding",
    ))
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

    #[test]
    fn dispatch_request_sends_binary_and_json_payloads() {
        fn bin_handler(_: &Request) -> HttpResponse {
            HttpResponse::binary(
                200,
                "application/octet-stream",
                vec![0xDE, 0xAD, 0xBE, 0xEF],
            )
        }
        fn json_handler(_: &Request) -> HttpResponse {
            HttpResponse::json(200, r#"{"ok":true}"#)
        }
        fn no_certs() -> Vec<&'static str> {
            Vec::new()
        }
        fn never(_: &str) -> bool {
            false
        }
        fn no_early() -> bool {
            false
        }
        static BIN_SVC: super::super::HttpsService = super::super::HttpsService {
            name: "test-bin",
            cert_names: no_certs,
            is_host: never,
            handle: bin_handler,
            upgrade: None,
            plain_upgrade: None,
            reads_root_early: no_early,
        };
        static JSON_SVC: super::super::HttpsService = super::super::HttpsService {
            name: "test-json",
            cert_names: no_certs,
            is_host: never,
            handle: json_handler,
            upgrade: None,
            plain_upgrade: None,
            reads_root_early: no_early,
        };
        let req = Request {
            method: "GET".into(),
            path: "/asset.bin".into(),
            headers: Vec::new(),
            body: Vec::new(),
        };
        let mut out = Vec::new();
        assert!(!dispatch_request(&mut out, &BIN_SVC, &req, true));
        let sep = find(&out, b"\r\n\r\n").expect("http header separator");
        let head = std::str::from_utf8(&out[..sep]).expect("utf8 head");
        assert!(head.contains("HTTP/1.1 200 OK"));
        assert!(head.contains("Content-Type: application/octet-stream\r\n"));
        assert!(head.contains("Content-Length: 4\r\n"));
        assert_eq!(&out[sep + 4..], &[0xDE, 0xAD, 0xBE, 0xEF]);

        let mut out2 = Vec::new();
        assert!(dispatch_request(&mut out2, &JSON_SVC, &req, false));
        let sep2 = find(&out2, b"\r\n\r\n").expect("http header separator");
        let head2 = std::str::from_utf8(&out2[..sep2]).expect("utf8 head");
        assert!(head2.contains("Content-Type: application/json; charset=utf-8\r\n"));
        assert_eq!(&out2[sep2 + 4..], br#"{"ok":true}"#);
    }

    #[test]
    fn serve_plain_handles_cleartext_http_request() {
        crate::register_host_services();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let server = std::thread::spawn(move || {
            let (sock, _) = listener.accept().expect("accept");
            serve_plain(sock);
        });
        let mut client = TcpStream::connect(addr).expect("connect");
        client
            .write_all(b"GET /v2/client/pc/steam/testtitle/authentication HTTP/1.1\r\nHost: discovery.services.gearboxsoftware.com\r\nConnection: close\r\n\r\n")
            .expect("write");
        let mut resp = Vec::new();
        client.read_to_end(&mut resp).expect("read");
        server.join().expect("server thread");
        let text = String::from_utf8_lossy(&resp);
        assert!(text.starts_with("HTTP/1.1 200 OK\r\n"), "got: {text}");
        assert!(text.contains("application/json"));
    }

    #[test]
    fn head_and_204_suppress_body_and_connection_close_matches_token_list() {
        fn ok_handler(_: &Request) -> HttpResponse {
            HttpResponse::json(200, r#"{"ok":true}"#)
        }
        fn no_content_handler(_: &Request) -> HttpResponse {
            HttpResponse::json(204, "ignored")
        }
        fn no_certs() -> Vec<&'static str> {
            Vec::new()
        }
        fn never(_: &str) -> bool {
            false
        }
        fn no_early() -> bool {
            false
        }
        static OK_SVC: super::super::HttpsService = super::super::HttpsService {
            name: "test-ok",
            cert_names: no_certs,
            is_host: never,
            handle: ok_handler,
            upgrade: None,
            plain_upgrade: None,
            reads_root_early: no_early,
        };
        static NC_SVC: super::super::HttpsService = super::super::HttpsService {
            name: "test-204",
            cert_names: no_certs,
            is_host: never,
            handle: no_content_handler,
            upgrade: None,
            plain_upgrade: None,
            reads_root_early: no_early,
        };
        let head_req = Request {
            method: "HEAD".into(),
            path: "/check".into(),
            headers: vec![("Connection".into(), "keep-alive, close".into())],
            body: Vec::new(),
        };
        assert!(connection_closes(&head_req));
        let mut out = Vec::new();
        assert!(!dispatch_request(&mut out, &OK_SVC, &head_req, true));
        let sep = find(&out, b"\r\n\r\n").expect("header separator");
        let head = std::str::from_utf8(&out[..sep]).expect("utf8 head");
        assert!(head.contains("Content-Length: 11\r\n"));
        assert!(out[sep + 4..].is_empty(), "HEAD response must have no body");

        let get_req = Request {
            method: "GET".into(),
            path: "/empty".into(),
            headers: vec![("Connection".into(), "keep-alive".into())],
            body: Vec::new(),
        };
        assert!(!connection_closes(&get_req));
        let mut out2 = Vec::new();
        assert!(dispatch_request(&mut out2, &NC_SVC, &get_req, false));
        let sep2 = find(&out2, b"\r\n\r\n").expect("header separator");
        let head2 = std::str::from_utf8(&out2[..sep2]).expect("utf8 head");
        assert!(head2.starts_with("HTTP/1.1 204 No Content\r\n"));
        assert!(!head2.contains("Content-Length:"));
        assert!(out2[sep2 + 4..].is_empty());
    }

    #[test]
    fn multi_header_transfer_encoding_and_connection_close_preserve_framing() {
        let hdrs = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
            pairs
                .iter()
                .map(|(k, v)| ((*k).into(), (*v).into()))
                .collect()
        };
        assert!(!transfer_encoding_chunked(&hdrs(&[])).unwrap());
        assert!(
            transfer_encoding_chunked(&hdrs(&[
                ("Transfer-Encoding", "gzip"),
                ("transfer-encoding", "chunked"),
            ]))
            .unwrap()
        );
        assert!(
            transfer_encoding_chunked(&hdrs(&[("Transfer-Encoding", "gzip, chunked")])).unwrap()
        );
        assert!(transfer_encoding_chunked(&hdrs(&[("Transfer-Encoding", "gzip")])).is_err());
        assert!(
            transfer_encoding_chunked(&hdrs(&[("Transfer-Encoding", "chunked, gzip")])).is_err()
        );
        assert!(transfer_encoding_chunked(&hdrs(&[("Transfer-Encoding", "not-chunked")])).is_err());

        let multi_conn = Request {
            method: "GET".into(),
            path: "/".into(),
            headers: hdrs(&[("Connection", "keep-alive"), ("connection", "close")]),
            body: Vec::new(),
        };
        assert!(connection_closes(&multi_conn));

        struct MemStream {
            cursor: io::Cursor<Vec<u8>>,
        }
        impl Read for MemStream {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.cursor.read(buf)
            }
        }
        impl Write for MemStream {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let wire = concat!(
            "POST /first HTTP/1.1\r\n",
            "Host: example.com\r\n",
            "Transfer-Encoding: gzip\r\n",
            "Transfer-Encoding: chunked\r\n",
            "\r\n",
            "5\r\nhello\r\n0\r\n\r\n",
            "GET /second HTTP/1.1\r\n",
            "Host: example.com\r\n",
            "\r\n",
        );
        let mut stream = MemStream {
            cursor: io::Cursor::new(wire.as_bytes().to_vec()),
        };
        let mut pending = Vec::new();
        let first = read_request(&mut stream, &mut pending)
            .expect("first request")
            .expect("some first");
        assert_eq!(first.path, "/first");
        assert_eq!(first.body, b"hello");

        let second = read_request(&mut stream, &mut pending)
            .expect("second request")
            .expect("some second");
        assert_eq!(second.method, "GET");
        assert_eq!(second.path, "/second");
        assert!(second.body.is_empty());
    }

    #[test]
    fn serve_plain_routes_photon_cleartext_websocket_upgrade() {
        crate::register_host_services();
        assert_eq!(
            super::super::service_for(Some("ns.photonengine.io:80"))
                .expect("service")
                .name,
            "photon"
        );
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let server = std::thread::spawn(move || {
            let (sock, _) = listener.accept().expect("accept");
            serve_plain(sock);
        });
        let mut client = TcpStream::connect(addr).expect("connect");
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("set timeout");
        client
            .write_all(
                concat!(
                    "GET /?libversion=4.1.6.10&sid=10&app=testapp HTTP/1.1\r\n",
                    "Host: ns.photonengine.io:80\r\n",
                    "Upgrade: websocket\r\n",
                    "Connection: Upgrade\r\n",
                    "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n",
                    "Sec-WebSocket-Protocol: GpBinaryV18\r\n",
                    "Sec-WebSocket-Version: 13\r\n",
                    "\r\n",
                )
                .as_bytes(),
            )
            .expect("write");
        let mut head = Vec::new();
        let mut b = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            if client.read_exact(&mut b).is_err() {
                break;
            }
            head.push(b[0]);
        }
        let text = String::from_utf8_lossy(&head);
        assert!(
            text.starts_with("HTTP/1.1 101"),
            "expected Photon WS 101 upgrade on port 80, got: {text}"
        );
        assert!(
            text.contains("Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n"),
            "got: {text}"
        );
        assert!(
            text.contains("Sec-WebSocket-Protocol: GpBinaryV18\r\n"),
            "got: {text}"
        );
        drop(client);
        server.join().expect("server thread");
    }

    #[test]
    fn take_prefix_handles_exact_and_partial_lengths() {
        let mut partial = b"abcdef".to_vec();
        assert_eq!(take_prefix(&mut partial, 3), b"abc");
        assert_eq!(partial, b"def");

        let mut exact = b"xyz".to_vec();
        assert_eq!(take_prefix(&mut exact, 3), b"xyz");
        assert!(exact.is_empty());

        let mut empty = Vec::new();
        assert!(take_prefix(&mut empty, 0).is_empty());
        assert!(empty.is_empty());
    }

    #[test]
    fn dispatch_request_formats_headers_and_bodiless_statuses() {
        fn handler(req: &Request) -> HttpResponse {
            if req.path == "/empty" {
                HttpResponse {
                    status: 204,
                    content_type: "text/plain",
                    body: Vec::new(),
                    headers: vec![("X-Test".into(), "yes".into())],
                }
            } else {
                HttpResponse {
                    status: 200,
                    content_type: "application/json",
                    body: b"{}".to_vec(),
                    headers: vec![("X-A".into(), "1".into())],
                }
            }
        }
        fn no_cert_names() -> Vec<&'static str> {
            Vec::new()
        }
        fn no_host(_: &str) -> bool {
            false
        }
        fn no_root_early() -> bool {
            false
        }
        static SVC: super::super::HttpsService = super::super::HttpsService {
            name: "test",
            cert_names: no_cert_names,
            is_host: no_host,
            handle: handler,
            upgrade: None,
            plain_upgrade: None,
            reads_root_early: no_root_early,
        };
        let mut out = Vec::new();
        let req = Request {
            method: "GET".into(),
            path: "/ok".into(),
            headers: Vec::new(),
            body: Vec::new(),
        };
        assert!(!dispatch_request(&mut out, &SVC, &req, true));
        assert_eq!(
            out,
            b"HTTP/1.1 200 OK\r\nX-A: 1\r\nContent-Type: application/json\r\nContent-Length: 2\r\nX-RequestId: peerparty\r\nConnection: close\r\n\r\n{}"
        );
        let mut out204 = Vec::new();
        let req204 = Request {
            method: "GET".into(),
            path: "/empty".into(),
            headers: Vec::new(),
            body: Vec::new(),
        };
        assert!(dispatch_request(&mut out204, &SVC, &req204, false));
        assert_eq!(
            out204,
            b"HTTP/1.1 204 No Content\r\nX-Test: yes\r\nX-RequestId: peerparty\r\n\r\n"
        );
    }
}
