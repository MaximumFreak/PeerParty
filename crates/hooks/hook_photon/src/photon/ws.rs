//! Photon's WebSocket transport (`ConnectionProtocol.WebSocket`), served like TCP: each
//! WebSocket connection becomes an ENet peer of the server's own (host.rs).
//!
//! What the client does, as seen from Photon's own client on the wire:
//! - It opens `ws://<server>:<port>/?libversion=<a.b.c.d>&sid=<n>&app=<id>` (plus
//!   `&xInit=` when it carries a token) with the serialization protocol as the
//!   subprotocol (`GpBinaryV16` / `GpBinaryV18`).
//! - Each binary message is one Photon message (`0xF3 ...`) without TCP's 7-byte frame.
//! - Without a token it sends no Init: its first message is a ping, an internal
//!   operation request (kind 6, code 1, parameter 1 = its time), and the answer (kind
//!   7, parameters 1 = its time, 2 = the server's) counts as the Init response. So the
//!   Init the server needs is made here from the URL, and pings are answered here.
//! - With a token it sends TCP's framed Init (`0xFB`, length, channel, mode, then the
//!   HTTP-style Init with the token), which goes to the server as it is.
//!
//! WebSocket framing per RFC 6455 is util/ws.rs's (shared with Unity's Wire).

use super::message::Proto;
use super::value::{Msg, Response, Value};
use std::io::{self, Read, Write};
use std::net::TcpStream;

const MAX_MESSAGE: usize = super::enet::MAX_MESSAGE;
pub(crate) const MAX_HEAD: usize = 16 << 10;
const HEAD_PEEK_CHUNK: usize = 1024;
const HEAD_INIT_CAP: usize = 512;

pub use crate::util::ws::{OP_BINARY, OP_CLOSE, OP_PING, OP_PONG, frame};

/// What the client asked for in its handshake.
pub struct Handshake {
    pub proto: Proto,
    /// The Init to hand the server, unless the client sends its own (token).
    pub init: Option<Vec<u8>>,
}

fn query_param<'a>(query: &'a str, name: &str) -> Option<&'a str> {
    query.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        (k == name).then_some(v)
    })
}

/// A query value that goes into the init line as it is: a name, number or version
/// (letters, digits, `.`, `-`, `_`), else None (the default is used), so nothing a
/// client puts there adds to or breaks that line.
fn plain_param<'a>(query: &'a str, name: &str) -> Option<&'a str> {
    query_param(query, name).filter(|v| {
        !v.is_empty()
            && v.len() <= 64
            && v.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    })
}

fn handshake_too_long() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "handshake too long")
}

/// Finds how many bytes from `chunk` complete `\r\n\r\n` when appended to `accum`.
/// Handles `\r\n\r\n` split across the boundary between `accum` and `chunk`.
fn find_header_end_in_chunk(accum: &[u8], chunk: &[u8]) -> Option<usize> {
    let tail = accum.get(accum.len().saturating_sub(3)..).unwrap_or(accum);
    for i in 1..=chunk.len().min(3) {
        if tail.len() + i < 4 {
            continue;
        }
        let mut window = [0u8; 4];
        let from_tail = 4 - i;
        if let Some((dst1, dst2)) = window.split_at_mut_checked(from_tail)
            && let (Some(src1), Some(src2)) = (tail.get(tail.len() - from_tail..), chunk.get(..i))
        {
            dst1.copy_from_slice(src1);
            dst2.copy_from_slice(src2);
        }
        if &window == b"\r\n\r\n" {
            return Some(i);
        }
    }
    chunk
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|pos| pos + 4)
}

/// Reads an HTTP handshake header terminated by `\r\n\r\n` using `peek` to inspect
/// up to `HEAD_PEEK_CHUNK` bytes at a time and `read_exact` to consume only the header
/// bytes, leaving any pipelined frame bytes unread in the stream.
fn read_head_with_peek<S>(
    stream: &mut S,
    mut peek: impl FnMut(&S, &mut [u8]) -> io::Result<usize>,
    mut read_exact: impl FnMut(&mut S, &mut [u8]) -> io::Result<()>,
) -> io::Result<Vec<u8>> {
    let mut head = Vec::with_capacity(HEAD_INIT_CAP);
    let mut chunk = [0u8; HEAD_PEEK_CHUNK];
    loop {
        if head.len() > MAX_HEAD {
            return Err(handshake_too_long());
        }
        let limit = (MAX_HEAD + 1 - head.len()).min(HEAD_PEEK_CHUNK);
        let Some(peek_buf) = chunk.get_mut(..limit) else {
            return Err(handshake_too_long());
        };
        let n = match peek(stream, peek_buf) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "failed to fill whole buffer",
                ));
            }
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        let slice = chunk.get(..n).unwrap_or(&chunk);
        if let Some(take) = find_header_end_in_chunk(&head, slice) {
            let start = head.len();
            head.resize(start + take, 0);
            if let Some(dst) = head.get_mut(start..) {
                read_exact(stream, dst)?;
            }
            return Ok(head);
        }
        let start = head.len();
        head.resize(start + n, 0);
        if let Some(dst) = head.get_mut(start..) {
            read_exact(stream, dst)?;
        }
    }
}

/// Reads a WebSocket HTTP upgrade header from a `TcpStream` via `peek` + exact consume,
/// preserving any pipelined WebSocket frame bytes in the OS socket buffer.
pub(crate) fn read_head_tcp(s: &mut TcpStream) -> io::Result<Vec<u8>> {
    read_head_with_peek(s, TcpStream::peek, Read::read_exact)
}

#[cfg(test)]
fn read_head_exact(s: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut head = Vec::with_capacity(HEAD_INIT_CAP);
    let mut b = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() > MAX_HEAD {
            return Err(handshake_too_long());
        }
        s.read_exact(&mut b)?;
        head.push(b[0]);
    }
    Ok(head)
}

/// Reads the client's upgrade request and answers it (101). Err when it isn't one.
#[cfg(test)]
pub fn accept(s: &mut (impl Read + Write)) -> io::Result<Handshake> {
    let head = read_head_exact(s)?;
    accept_head(&head, s)
}

/// Answers an already-read WebSocket upgrade request header on `s` (101).
pub(crate) fn accept_head(head: &[u8], s: &mut impl Write) -> io::Result<Handshake> {
    let text = String::from_utf8_lossy(head);
    let mut lines = text.split("\r\n");
    let target = lines
        .next()
        .and_then(|l| l.split(' ').nth(1))
        .unwrap_or("/");
    let mut key = None;
    let mut protocols = String::new();
    for l in lines {
        let Some((k, v)) = l.split_once(':') else {
            continue;
        };
        let k = k.trim();
        if k.eq_ignore_ascii_case("sec-websocket-key") {
            key = Some(v.trim());
        } else if k.eq_ignore_ascii_case("sec-websocket-protocol") {
            let v = v.trim();
            if !v.is_empty() {
                if !protocols.is_empty() {
                    protocols.push_str(", ");
                }
                protocols.push_str(v);
            }
        }
    }
    let Some(key) = key else {
        crate::util::http::write_http_error(s, "400 Bad Request", "");
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a WebSocket upgrade",
        ));
    };
    let offered: Vec<&str> = protocols
        .split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    let chosen = ["GpBinaryV18", "GpBinaryV16"]
        .into_iter()
        .find(|p| offered.contains(p));
    let accept = crate::util::ws::accept_key(key);
    let mut reply = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n"
    );
    if let Some(p) = chosen {
        reply.push_str("Sec-WebSocket-Protocol: ");
        reply.push_str(p);
        reply.push_str("\r\n");
    }
    reply.push_str("\r\n");
    s.write_all(reply.as_bytes())?;
    let proto = if chosen == Some("GpBinaryV16") {
        Proto::V16
    } else {
        Proto::V18
    };
    let query = target.split_once('?').map(|(_, q)| q).unwrap_or("");
    let init = if query_param(query, "xInit").is_some() {
        None
    } else {
        let app = plain_param(query, "app").unwrap_or("LoadBalancing");
        let version = plain_param(query, "libversion").unwrap_or("4.1.0.0");
        let sid = plain_param(query, "sid").unwrap_or("0");
        let ipv6 = if query_param(query, "IPv6").is_some() {
            "&IPv6"
        } else {
            ""
        };
        Some(format!("POST /?init&app={app}&clientversion={version}&protocol={}&sid={sid}{ipv6} HTTP/1.1\r\n\r\n", proto.name()).into_bytes())
    };
    Ok(Handshake { proto, init })
}

/// Reads one frame: (fin, opcode, unmasked payload), no longer than a Photon message.
pub fn read_frame(s: &mut impl Read) -> io::Result<(bool, u8, Vec<u8>)> {
    crate::util::ws::read_frame(s, MAX_MESSAGE)
}

/// What one whole client message is for the server.
pub enum Message {
    /// A Photon message for the server (a framed Init with its frame taken off).
    ToServer(Vec<u8>),
    /// A ping, with the answer to send back.
    Ping(Vec<u8>),
    /// A malformed framed message that should be dropped.
    Drop,
}

/// Sorts a client message; `server_time` stamps ping answers.
pub fn sort(msg: Vec<u8>, proto: Proto, server_time: i32) -> Message {
    if msg.first() == Some(&0xFB)
        && let Some(len_bytes) = msg.get(1..5).and_then(|s| <[u8; 4]>::try_from(s).ok())
        && msg.len() >= 7
    {
        let len = u32::from_be_bytes(len_bytes) as usize;
        if len < 7 || len > msg.len() {
            return Message::Drop;
        }
        if let Some(body) = msg.get(7..len) {
            return Message::ToServer(body.to_vec());
        }
    }
    // An internal operation request (kind 6), code 1: a ping.
    if msg.first().is_some_and(|b| matches!(b, 0xF3 | 0xFD))
        && msg.get(1).is_some_and(|b| b & 0x7F == 6)
        && msg.get(2) == Some(&1)
        && let Ok((Msg::InternalRequest(q), _)) = proto.decode(&msg, None)
    {
        let theirs = q
            .params
            .iter()
            .find(|(k, _)| *k == 1)
            .map(|(_, v)| v.clone())
            .unwrap_or(Value::Int(0));
        let resp = Msg::InternalResponse(Response {
            code: 1,
            ret: 0,
            debug: None,
            params: vec![(1, theirs), (2, Value::Int(server_time))],
        });
        if let Ok(bytes) = proto.encode(&resp, None) {
            return Message::Ping(bytes);
        }
    }
    Message::ToServer(msg)
}

#[cfg(test)]
mod tests {
    use super::super::value::Request;
    use super::*;

    use crate::util::ws::DuplexMock;

    #[test]
    fn handshake_answers_with_the_rfc_example_key_and_makes_the_init() {
        let req = "GET /?libversion=4.1.6.10&sid=10&app=myapp HTTP/1.1\r\nHost: ns\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
                   Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Protocol: GpBinaryV16\r\nSec-WebSocket-Version: 13\r\n\r\n";
        let mut d = DuplexMock {
            read_buf: io::Cursor::new(req.as_bytes().to_vec()),
            written: Vec::new(),
        };
        let h = accept(&mut d).unwrap();
        let reply = String::from_utf8(d.written).unwrap();
        assert!(
            reply.contains("Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n"),
            "{reply}"
        );
        assert!(reply.contains("Sec-WebSocket-Protocol: GpBinaryV16\r\n"));
        assert_eq!(h.proto, Proto::V16);
        let hello = super::super::message::parse_hello(&h.init.unwrap()).unwrap();
        assert_eq!(hello.init.app_id, "myapp");
        assert_eq!((hello.init.proto_major, hello.init.proto_minor), (1, 6));
        assert!(hello.token.is_none());
        // With a token the client sends its own Init.
        let req = req.replace("app=myapp", "app=myapp&xInit=");
        let mut d = DuplexMock {
            read_buf: io::Cursor::new(req.into_bytes()),
            written: Vec::new(),
        };
        assert!(accept(&mut d).unwrap().init.is_none());
    }

    #[test]
    fn multiple_sec_websocket_protocol_headers_are_combined() {
        let req = "GET /?app=myapp HTTP/1.1\r\nHost: ns\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
                   Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
                   Sec-WebSocket-Protocol: GpBinaryV18\r\n\
                   Sec-WebSocket-Protocol: GpBinaryV16\r\n\
                   Sec-WebSocket-Version: 13\r\n\r\n";
        let mut d = DuplexMock {
            read_buf: io::Cursor::new(req.as_bytes().to_vec()),
            written: Vec::new(),
        };
        let h = accept(&mut d).unwrap();
        let reply = String::from_utf8(d.written).unwrap();
        assert!(
            reply.contains("Sec-WebSocket-Protocol: GpBinaryV18\r\n"),
            "{reply}"
        );
        assert_eq!(h.proto, Proto::V18);
    }

    #[test]
    fn frames_round_trip_and_pings_are_answered() {
        for n in [5usize, 300, 70000] {
            let payload = vec![7u8; n];
            let f = frame(OP_BINARY, &payload);
            let (fin, op, got) = read_frame(&mut io::Cursor::new(f)).unwrap();
            assert!(fin && op == OP_BINARY && got == payload);
        }
        // A masked client frame.
        let mut f = vec![0x82, 0x83, 1, 2, 3, 4];
        f.extend([b'a' ^ 1, b'b' ^ 2, b'c' ^ 3]);
        assert_eq!(read_frame(&mut io::Cursor::new(f)).unwrap().2, b"abc");
        for proto in [Proto::V16, Proto::V18] {
            let ping = proto
                .encode(
                    &Msg::InternalRequest(Request {
                        code: 1,
                        params: vec![(1, Value::Int(1234))],
                    }),
                    None,
                )
                .unwrap();
            let Message::Ping(answer) = sort(ping, proto, 99) else {
                panic!("not a ping")
            };
            let (Msg::InternalResponse(r), _) = proto.decode(&answer, None).unwrap() else {
                panic!("not a response")
            };
            assert_eq!(r.code, 1);
            assert!(
                r.params.contains(&(1, Value::Int(1234)))
                    && r.params.contains(&(2, Value::Int(99)))
            );
        }
        let framed_init = [vec![0xFB, 0, 0, 0, 11, 0, 1], b"POST".to_vec()].concat();
        assert!(matches!(sort(framed_init, Proto::V18, 0), Message::ToServer(m) if m == b"POST"));
        // Trailing bytes past the 0xFB frame length are trimmed, and 0xFD pings are answered.
        let padded_init = [vec![0xFB, 0, 0, 0, 11, 0, 1], b"POSTEXTRA".to_vec()].concat();
        assert!(matches!(sort(padded_init, Proto::V18, 0), Message::ToServer(m) if m == b"POST"));
        // Malformed 0xFB frames (length < 7 or length > msg.len()) are dropped rather than clamped.
        let too_short = [vec![0xFB, 0, 0, 0, 6, 0, 1], b"POST".to_vec()].concat();
        assert!(matches!(sort(too_short, Proto::V18, 0), Message::Drop));
        let truncated = [vec![0xFB, 0, 0, 0, 99, 0, 1], b"POST".to_vec()].concat();
        assert!(matches!(sort(truncated, Proto::V18, 0), Message::Drop));
        let mut fd_ping = Proto::V18
            .encode(
                &Msg::InternalRequest(Request {
                    code: 1,
                    params: vec![(1, Value::Int(77))],
                }),
                None,
            )
            .unwrap();
        fd_ping[0] = 0xFD;
        assert!(matches!(sort(fd_ping, Proto::V18, 42), Message::Ping(_)));
    }

    struct FakePeekStream {
        data: Vec<u8>,
        pos: usize,
        max_chunk: usize,
    }

    impl FakePeekStream {
        fn new(data: Vec<u8>, max_chunk: usize) -> Self {
            Self {
                data,
                pos: 0,
                max_chunk,
            }
        }

        fn peek(&self, buf: &mut [u8]) -> io::Result<usize> {
            let avail = self.data.len().saturating_sub(self.pos);
            let n = avail.min(buf.len()).min(self.max_chunk);
            buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
            Ok(n)
        }

        fn read_exact(&mut self, buf: &mut [u8]) -> io::Result<()> {
            let end = self.pos + buf.len();
            if end > self.data.len() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "failed to fill whole buffer",
                ));
            }
            buf.copy_from_slice(&self.data[self.pos..end]);
            self.pos = end;
            Ok(())
        }
    }

    #[test]
    fn read_head_with_peek_handles_normal_and_pipelined_frames() -> io::Result<()> {
        let req = b"GET /?app=myapp HTTP/1.1\r\nHost: ns\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n";
        let trailing_frame = frame(OP_BINARY, b"hello-ws");
        let mut wire = req.to_vec();
        wire.extend_from_slice(&trailing_frame);

        let mut stream = FakePeekStream::new(wire, HEAD_PEEK_CHUNK);
        let head = read_head_with_peek(
            &mut stream,
            FakePeekStream::peek,
            FakePeekStream::read_exact,
        )?;
        assert_eq!(head, req);
        assert_eq!(&stream.data[stream.pos..], trailing_frame.as_slice());
        Ok(())
    }

    #[test]
    fn read_head_with_peek_handles_split_terminator_boundaries() -> io::Result<()> {
        let req = b"GET / HTTP/1.1\r\nHost: a\r\n\r\n";
        let trailing = b"\x82\x03abc";
        let mut wire = req.to_vec();
        wire.extend_from_slice(trailing);

        for chunk_size in [1usize, 2, 3, 4, 5, 7, 13, 24, 25, 26, 27] {
            let mut stream = FakePeekStream::new(wire.clone(), chunk_size);
            let head = read_head_with_peek(
                &mut stream,
                FakePeekStream::peek,
                FakePeekStream::read_exact,
            )?;
            assert_eq!(head, req, "chunk_size={chunk_size}");
            assert_eq!(
                &stream.data[stream.pos..],
                trailing.as_slice(),
                "chunk_size={chunk_size}"
            );
        }
        Ok(())
    }

    #[test]
    fn read_head_with_peek_retries_interrupted() -> io::Result<()> {
        let req = b"GET / HTTP/1.1\r\nHost: a\r\n\r\n";
        let mut calls = 0usize;
        let mut stream = FakePeekStream::new(req.to_vec(), HEAD_PEEK_CHUNK);
        let head = read_head_with_peek(
            &mut stream,
            |s, buf| {
                calls += 1;
                if calls == 1 {
                    return Err(io::Error::from(io::ErrorKind::Interrupted));
                }
                s.peek(buf)
            },
            FakePeekStream::read_exact,
        )?;
        assert_eq!(head, req);
        assert_eq!(calls, 2);
        Ok(())
    }

    #[test]
    fn read_head_with_peek_rejects_oversized_and_eof() {
        let oversized = vec![b'A'; MAX_HEAD + 16];
        let mut stream = FakePeekStream::new(oversized, HEAD_PEEK_CHUNK);
        let err = read_head_with_peek(
            &mut stream,
            FakePeekStream::peek,
            FakePeekStream::read_exact,
        )
        .err();
        assert_eq!(err.map(|e| e.kind()), Some(io::ErrorKind::InvalidData));

        let truncated = b"GET / HTTP/1.1\r\nHost: a\r\n".to_vec();
        let mut stream = FakePeekStream::new(truncated, HEAD_PEEK_CHUNK);
        let err = read_head_with_peek(
            &mut stream,
            FakePeekStream::peek,
            FakePeekStream::read_exact,
        )
        .err();
        assert_eq!(err.map(|e| e.kind()), Some(io::ErrorKind::UnexpectedEof));
    }

    #[test]
    fn read_head_tcp_preserves_pipelined_ws_frame() -> io::Result<()> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let req = b"GET /?app=testapp HTTP/1.1\r\nHost: ns\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n";
        let payload = b"pipelined-frame-payload";
        let ws_frame = frame(OP_BINARY, payload);
        let (done_tx, done_rx) = std::sync::mpsc::channel();

        let writer = std::thread::spawn(move || -> io::Result<()> {
            let mut client = TcpStream::connect(addr)?;
            let mut combined = req.to_vec();
            combined.extend_from_slice(&ws_frame);
            client.write_all(&combined)?;
            client.flush()?;
            // Keep the client socket open until the server finishes writing 101 and
            // reading the pipelined frame; dropping early causes WSAECONNABORTED (10053)
            // on Windows TCP loopback after the server writes to the closed peer.
            let _ = done_rx.recv();
            Ok(())
        });

        let (mut server, _) = listener.accept()?;
        server.set_read_timeout(Some(std::time::Duration::from_secs(5)))?;
        let head = read_head_tcp(&mut server)?;
        assert_eq!(head, req);
        let _hs = accept_head(&head, &mut server)?;
        let (fin, op, got) = read_frame(&mut server)?;
        let _ = done_tx.send(());
        assert!(fin);
        assert_eq!(op, OP_BINARY);
        assert_eq!(got, payload);
        writer
            .join()
            .map_err(|_| io::Error::other("writer thread panicked"))??;
        Ok(())
    }
}
