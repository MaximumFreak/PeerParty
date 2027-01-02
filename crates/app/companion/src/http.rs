//! Minimal HTTP/1.1 request parser and static asset responder for the Companion Screen
//! web receiver, PWA manifest, and RFC 6455 WebSocket upgrade endpoint.

use std::collections::HashMap;
use std::io::{self, IoSlice, Read, Write};
use std::time::{Duration, Instant};

use crate::ws;

/// Maximum size of an HTTP/1.1 request header block (prevents slowloris / memory DoS).
const MAX_HTTP_HEADER_BYTES: usize = 8 * 1024;
/// Total wall-clock deadline for receiving a complete HTTP/1.1 request header block.
pub const HEADER_TIMEOUT: Duration = Duration::from_secs(5);

/// Parsed HTTP/1.1 request line and lowercased headers.
#[derive(Clone, Debug)]
pub struct HttpRequest {
    /// Request method (`"GET"`, `"HEAD"`, etc.).
    pub method: String,
    /// Request target path without query string (e.g. `"/"`, `"/ws"`, `"/manifest.webmanifest"`).
    pub path: String,
    /// Raw query string (after `?`), if any.
    pub query: String,
    /// Lowercased HTTP header map.
    pub headers: HashMap<String, String>,
}

impl HttpRequest {
    /// Returns a header value by case-insensitive name.
    pub fn header(&self, name: &str) -> Option<&str> {
        if name.bytes().all(|b| !b.is_ascii_uppercase()) {
            return self.headers.get(name).map(String::as_str);
        }
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }

    /// True if the client requested a WebSocket upgrade on this request.
    pub fn is_ws_upgrade(&self) -> bool {
        self.header("upgrade")
            .is_some_and(|v| v.eq_ignore_ascii_case("websocket"))
            && self.header("sec-websocket-key").is_some()
    }

    /// True if the client accepts gzip response encoding.
    pub fn accepts_gzip(&self) -> bool {
        self.header("accept-encoding").is_some_and(|v| {
            v.split(',').any(|entry| {
                let mut parts = entry.split(';');
                let Some(coding) = parts.next().map(str::trim) else {
                    return false;
                };
                if !coding.eq_ignore_ascii_case("gzip") && !coding.eq_ignore_ascii_case("x-gzip") {
                    return false;
                }
                for param in parts {
                    let param = param.trim();
                    if let Some((k, val)) = param.split_once('=')
                        && k.trim().eq_ignore_ascii_case("q")
                        && val.trim().parse::<f32>().is_ok_and(|q| q <= 0.0)
                    {
                        return false;
                    }
                }
                true
            })
        })
    }
}

/// Reads and parses a single HTTP/1.1 request header block from `stream` using
/// buffered reads, returning any unread bytes received past `\r\n\r\n`.
pub fn read_request_buffered<R: Read>(stream: &mut R) -> io::Result<(HttpRequest, Vec<u8>)> {
    read_request_buffered_with_deadline(stream, HEADER_TIMEOUT, |_, _| {})
}

/// Reads and parses a single HTTP/1.1 request header block from `stream`, enforcing a
/// total wall-clock `timeout` and updating the remaining timeout via `set_timeout` before
/// each `read()` so slowloris clients cannot stall a connection slot indefinitely.
pub fn read_request_buffered_with_deadline<R: Read>(
    stream: &mut R,
    timeout: Duration,
    mut set_timeout: impl FnMut(&R, Duration),
) -> io::Result<(HttpRequest, Vec<u8>)> {
    let (raw, leftover) = read_header_bytes(stream, timeout, &mut set_timeout)?;
    let req = parse_request_headers(&raw)?;
    Ok((req, leftover))
}

fn read_header_bytes<R: Read>(
    stream: &mut R,
    timeout: Duration,
    set_timeout: &mut impl FnMut(&R, Duration),
) -> io::Result<(Vec<u8>, Vec<u8>)> {
    let deadline = Instant::now() + timeout;
    let mut raw = Vec::with_capacity(1024);
    let mut buf = [0u8; 2048];
    loop {
        let now = Instant::now();
        if now >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "HTTP header read deadline exceeded",
            ));
        }
        let remaining = deadline.saturating_duration_since(now);
        set_timeout(stream, remaining.max(Duration::from_millis(1)));
        let n = stream.read(&mut buf)?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "connection closed before HTTP headers",
            ));
        }
        let search_start = raw.len().saturating_sub(3);
        if let Some(chunk) = buf.get(..n) {
            raw.extend_from_slice(chunk);
        }
        if let Some(rel) = raw
            .get(search_start..)
            .and_then(|s| s.windows(4).position(|w| w == b"\r\n\r\n"))
        {
            let header_end = search_start + rel;
            let total_header_len = header_end + 4;
            if total_header_len > MAX_HTTP_HEADER_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "HTTP header too large",
                ));
            }
            let leftover = raw.split_off(total_header_len);
            raw.truncate(header_end);
            return Ok((raw, leftover));
        }
        if raw.len() > MAX_HTTP_HEADER_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "HTTP header too large",
            ));
        }
    }
}

fn parse_request_headers(header_bytes: &[u8]) -> io::Result<HttpRequest> {
    let text = std::str::from_utf8(header_bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-UTF8 HTTP header"))?;
    let mut lines = text.split("\r\n");
    let req_line = lines
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing request line"))?;
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("/");
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target.to_string(), String::new()),
    };
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    Ok(HttpRequest {
        method,
        path,
        query,
        headers,
    })
}

fn write_all_vectored<W: Write>(stream: &mut W, a: &[u8], b: &[u8]) -> io::Result<()> {
    let mut off_a = 0usize;
    let mut off_b = 0usize;
    while off_a < a.len() || off_b < b.len() {
        let slice_a = a.get(off_a..).unwrap_or(&[]);
        let slice_b = b.get(off_b..).unwrap_or(&[]);
        let res = if slice_a.is_empty() {
            stream.write(slice_b)
        } else if slice_b.is_empty() {
            stream.write(slice_a)
        } else {
            stream.write_vectored(&[IoSlice::new(slice_a), IoSlice::new(slice_b)])
        };
        let n = match res {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "failed to write whole HTTP response",
                ));
            }
            Ok(n) => n,
            Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        let rem_a = slice_a.len();
        if n <= rem_a {
            off_a += n;
        } else {
            off_a = a.len();
            off_b += n - rem_a;
        }
    }
    Ok(())
}

/// Sends an HTTP/1.1 response with optional `Content-Encoding: gzip` and security headers.
pub fn write_response<W: Write>(
    stream: &mut W,
    status: &str,
    content_type: &str,
    body: &[u8],
    gzip: bool,
) -> io::Result<()> {
    let enc = if gzip {
        "Content-Encoding: gzip\r\nVary: Accept-Encoding\r\n"
    } else {
        ""
    };
    let hdr = format!(
        "HTTP/1.1 {status}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         {enc}\
         Cache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    write_all_vectored(stream, hdr.as_bytes(), body)?;
    stream.flush()
}

/// Completes the RFC 6455 HTTP/1.1 `101 Switching Protocols` handshake.
pub fn write_ws_upgrade<W: Write>(stream: &mut W, client_key: &str) -> io::Result<()> {
    let accept = ws::accept_key(client_key);
    let resp = format!(
        "HTTP/1.1 101 Switching Protocols\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Accept: {accept}\r\n\r\n"
    );
    stream.write_all(resp.as_bytes())?;
    stream.flush()
}

/// Gzip-compresses `input` using `miniz_oxide` with a valid RFC 1952 header + CRC32 trailer.
pub fn gzip_bytes(input: &[u8]) -> Vec<u8> {
    let deflated = miniz_oxide::deflate::compress_to_vec(input, 6);
    let mut out = Vec::with_capacity(10 + deflated.len() + 8);
    // RFC 1952 header: ID1, ID2, CM=deflate, FLG=0, MTIME=0, XFL=0, OS=unknown(255)
    out.extend_from_slice(&[0x1F, 0x8B, 0x08, 0x00, 0, 0, 0, 0, 0x00, 0xFF]);
    out.extend_from_slice(&deflated);
    let crc = crc32_ieee(input);
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&(input.len() as u32).to_le_bytes());
    out
}

const CRC32_IEEE_POLY: u32 = 0xEDB8_8320;

const CRC32_TABLE: [u32; 256] = make_crc32_table();

#[expect(
    clippy::indexing_slicing,
    reason = "compile-time const table init; slice::get_mut is not stable in const fn"
)]
const fn make_crc32_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut j = 0;
        while j < 8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (CRC32_IEEE_POLY & mask);
            j += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        let idx = usize::from((crc as u8) ^ b);
        let entry = CRC32_TABLE.get(idx).copied().unwrap_or(0);
        crc = (crc >> 8) ^ entry;
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn crc32_ieee_reference(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (CRC32_IEEE_POLY & mask);
            }
        }
        !crc
    }

    #[test]
    fn parses_get_and_ws_upgrade_requests() {
        let raw = b"GET /ws?foo=1 HTTP/1.1\r\nHost: 192.168.1.5:37890\r\nUpgrade: websocket\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nAccept-Encoding: gzip, br\r\n\r\n";
        let mut cur = Cursor::new(raw.as_slice());
        let (req, leftover) = read_request_buffered(&mut cur).expect("parse");
        assert!(leftover.is_empty());
        assert_eq!(req.method, "GET");
        assert_eq!(req.path, "/ws");
        assert_eq!(req.query, "foo=1");
        assert!(req.is_ws_upgrade());
        assert!(req.accepts_gzip());
    }

    #[test]
    fn gzip_produces_valid_rfc1952_stream() {
        let src = b"PeerParty Companion Screen HTML payload repeated repeated repeated!";
        let gz = gzip_bytes(src);
        assert_eq!(&gz[..3], &[0x1F, 0x8B, 0x08]);
        let inflated = miniz_oxide::inflate::decompress_to_vec(&gz[10..gz.len() - 8])
            .expect("valid deflate body");
        assert_eq!(inflated, src);
    }

    #[test]
    fn crc32_ieee_matches_known_rfc1952_vector() {
        assert_eq!(crc32_ieee(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32_ieee(b""), 0x0000_0000);
    }

    #[test]
    fn crc32_ieee_matches_reference_across_sizes_and_patterns() {
        let binary: Vec<u8> = (0..1024usize)
            .map(|i| ((i.wrapping_mul(131)).wrapping_add(i >> 3) ^ 0xA5) as u8)
            .collect();
        let make_payload = |len: usize| -> Vec<u8> {
            (0..len)
                .map(|i| ((i.wrapping_mul(251)).wrapping_add(0x80)) as u8)
                .collect()
        };
        let cases = [
            Vec::new(),
            vec![0x00],
            vec![0x01, 0x80, 0xFF],
            (0..15u8)
                .map(|i| i.wrapping_mul(17).wrapping_add(0xC3))
                .collect(),
            binary,
            make_payload(4 * 1024),
            make_payload(64 * 1024),
            make_payload(256 * 1024),
        ];
        for (idx, payload) in cases.iter().enumerate() {
            assert_eq!(
                crc32_ieee(payload),
                crc32_ieee_reference(payload),
                "crc32 mismatch on case {idx} (len={})",
                payload.len()
            );
        }
    }

    #[test]
    fn gzip_bytes_handles_1mb_payload_with_valid_rfc1952_header_and_trailer() {
        let len = 1024usize * 1024;
        let src: Vec<u8> = (0..len)
            .map(|i| ((i.wrapping_mul(37)).wrapping_add(i >> 8) ^ 0x5A) as u8)
            .collect();
        let gz = gzip_bytes(&src);
        assert!(gz.len() >= 18);
        assert_eq!(&gz[..2], &[0x1F, 0x8B]);
        assert_eq!(gz[2], 0x08);
        let trailer = &gz[gz.len() - 8..];
        let crc = u32::from_le_bytes([trailer[0], trailer[1], trailer[2], trailer[3]]);
        let isize = u32::from_le_bytes([trailer[4], trailer[5], trailer[6], trailer[7]]);
        assert_eq!(crc, crc32_ieee_reference(&src));
        assert_eq!(isize, src.len() as u32);
        let inflated = miniz_oxide::inflate::decompress_to_vec(&gz[10..gz.len() - 8])
            .expect("valid deflate body");
        assert_eq!(inflated.len(), src.len());
        assert_eq!(inflated, src);
    }

    struct OneByteReader<'a> {
        data: &'a [u8],
        pos: usize,
    }

    impl Read for OneByteReader<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.pos >= self.data.len() || buf.is_empty() {
                return Ok(0);
            }
            buf[0] = self.data[self.pos];
            self.pos += 1;
            Ok(1)
        }
    }

    struct CountingReader<'a> {
        data: &'a [u8],
        pos: usize,
        calls: usize,
    }

    impl Read for CountingReader<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.calls += 1;
            let remaining = &self.data[self.pos..];
            let n = remaining.len().min(buf.len());
            buf[..n].copy_from_slice(&remaining[..n]);
            self.pos += n;
            Ok(n)
        }
    }

    #[test]
    fn read_request_buffered_reads_in_single_call() {
        let raw =
            b"GET /api/info HTTP/1.1\r\nHost: 127.0.0.1:37890\r\nAccept-Encoding: gzip\r\n\r\n";
        let mut reader = CountingReader {
            data: raw,
            pos: 0,
            calls: 0,
        };
        let res = read_request_buffered(&mut reader);
        assert!(res.is_ok());
        if let Ok((req, leftover)) = res {
            assert_eq!(req.method, "GET");
            assert_eq!(req.path, "/api/info");
            assert!(req.accepts_gzip());
            assert!(leftover.is_empty());
        }
        assert_eq!(reader.calls, 1);
    }

    #[test]
    fn read_request_buffered_handles_fragmented_one_byte_reader() {
        let raw = b"GET /ws?token=abc HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n\x81\x02hi";
        let mut reader = OneByteReader { data: raw, pos: 0 };
        let res = read_request_buffered(&mut reader);
        assert!(res.is_ok());
        if let Ok((req, leftover)) = res {
            assert_eq!(req.method, "GET");
            assert_eq!(req.path, "/ws");
            assert_eq!(req.query, "token=abc");
            assert!(req.is_ws_upgrade());
            assert!(leftover.is_empty());
        }
        let mut trailing = Vec::new();
        let read_res = reader.read_to_end(&mut trailing);
        assert!(read_res.is_ok());
        assert_eq!(trailing, b"\x81\x02hi");
    }

    #[test]
    fn read_request_buffered_preserves_pipelined_trailing_bytes() {
        let headers = b"GET /ws HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nSec-WebSocket-Key: abc==\r\n\r\n";
        let pipelined = b"\x82\x84\x01\x02\x03\x04payload-after-upgrade";
        let mut wire = Vec::with_capacity(headers.len() + pipelined.len());
        wire.extend_from_slice(headers);
        wire.extend_from_slice(pipelined);

        let mut cur = Cursor::new(wire.as_slice());
        let res = read_request_buffered(&mut cur);
        assert!(res.is_ok());
        if let Ok((req, leftover)) = res {
            assert_eq!(req.path, "/ws");
            assert!(req.is_ws_upgrade());
            assert_eq!(leftover.as_slice(), pipelined.as_slice());
        }
    }

    #[test]
    fn read_request_buffered_enforces_max_header_bytes() {
        let prefix = b"GET / HTTP/1.1\r\nX-Pad: ";
        let suffix = b"\r\n\r\n";
        // Exact limit should succeed.
        let exact_pad = MAX_HTTP_HEADER_BYTES - prefix.len() - suffix.len();
        let mut exact = Vec::with_capacity(MAX_HTTP_HEADER_BYTES + 3);
        exact.extend_from_slice(prefix);
        exact.resize(exact.len() + exact_pad, b'a');
        exact.extend_from_slice(suffix);
        exact.extend_from_slice(b"xyz");
        let mut cur_ok = Cursor::new(exact.as_slice());
        let ok_res = read_request_buffered(&mut cur_ok);
        assert!(ok_res.is_ok());
        if let Ok((req, leftover)) = ok_res {
            assert_eq!(req.path, "/");
            let mut remaining = Vec::new();
            let read_res = io::Cursor::new(leftover)
                .chain(&mut cur_ok)
                .read_to_end(&mut remaining);
            assert!(read_res.is_ok());
            assert_eq!(remaining, b"xyz");
        }

        // One byte over limit should fail with InvalidData.
        let mut too_big = Vec::with_capacity(MAX_HTTP_HEADER_BYTES + 1);
        too_big.extend_from_slice(prefix);
        too_big.resize(too_big.len() + exact_pad + 1, b'a');
        too_big.extend_from_slice(suffix);
        let mut cur_err = Cursor::new(too_big.as_slice());
        let err_res = read_request_buffered(&mut cur_err);
        assert!(err_res.is_err());
        if let Err(err) = err_res {
            assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        }
    }

    #[test]
    fn read_request_buffered_reports_early_eof() {
        let partial = b"GET / HTTP/1.1\r\nHost: localhost\r\n";
        let mut cur = Cursor::new(partial.as_slice());
        let res = read_request_buffered(&mut cur);
        assert!(res.is_err());
        if let Err(err) = res {
            assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
        }

        let mut empty = Cursor::new([].as_slice());
        let empty_res = read_request_buffered(&mut empty);
        assert!(empty_res.is_err());
        if let Err(err) = empty_res {
            assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
        }
    }

    #[test]
    fn read_request_buffered_with_deadline_times_out_slowloris_reader() {
        struct SlowOneByteReader {
            data: &'static [u8],
            pos: usize,
            delay: Duration,
        }

        impl Read for SlowOneByteReader {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                std::thread::sleep(self.delay);
                if self.pos >= self.data.len() || buf.is_empty() {
                    return Ok(0);
                }
                buf[0] = self.data[self.pos];
                self.pos += 1;
                Ok(1)
            }
        }

        let mut reader = SlowOneByteReader {
            data: b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n",
            pos: 0,
            delay: Duration::from_millis(25),
        };
        let mut timeouts = Vec::new();
        let res = read_request_buffered_with_deadline(
            &mut reader,
            Duration::from_millis(40),
            |_, rem| timeouts.push(rem),
        );
        assert!(res.is_err());
        if let Err(err) = res {
            assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        }
        assert!(timeouts.len() >= 2, "expected multiple timeout updates");
        assert!(timeouts.iter().all(|d| !d.is_zero()));
        assert!(timeouts[1] < timeouts[0]);
    }

    #[test]
    fn header_and_accepts_gzip_handle_case_short_and_utf8() {
        let mut headers = HashMap::new();
        headers.insert("accept-encoding".to_string(), "br, GzIp;q=1.0".to_string());
        headers.insert("x-café".to_string(), "espresso".to_string());
        let mut req = HttpRequest {
            method: "GET".to_string(),
            path: "/".to_string(),
            query: String::new(),
            headers,
        };

        assert_eq!(req.header("accept-encoding"), Some("br, GzIp;q=1.0"));
        assert_eq!(req.header("Accept-Encoding"), Some("br, GzIp;q=1.0"));
        assert_eq!(req.header("x-café"), Some("espresso"));
        assert_eq!(req.header("X-CAFé"), Some("espresso"));
        assert_eq!(req.header(""), None);
        assert_eq!(req.header("a"), None);
        assert!(req.accepts_gzip());

        req.headers
            .insert("accept-encoding".to_string(), "café, gZiP".to_string());
        assert!(req.accepts_gzip());

        req.headers
            .insert("accept-encoding".to_string(), "gz".to_string());
        assert!(!req.accepts_gzip());

        req.headers
            .insert("accept-encoding".to_string(), "café".to_string());
        assert!(!req.accepts_gzip());

        req.headers.remove("accept-encoding");
        assert!(!req.accepts_gzip());
    }

    #[test]
    fn accepts_gzip_parses_rfc9110_codings_and_qvalues() {
        let accepts = |val: &str| {
            let mut headers = HashMap::new();
            headers.insert("accept-encoding".to_string(), val.to_string());
            HttpRequest {
                method: "GET".to_string(),
                path: "/".to_string(),
                query: String::new(),
                headers,
            }
            .accepts_gzip()
        };

        assert!(!accepts("gzip;q=0"));
        assert!(!accepts("gzip; q=0.0"));
        assert!(!accepts("gzip; q=0.000"));
        assert!(!accepts("X-GZIP;Q=0"));
        assert!(!accepts("x-gzip-disabled"));
        assert!(!accepts("not-gzip"));
        assert!(accepts("gzip, br"));
        assert!(accepts("x-gzip"));
        assert!(accepts("gzip;q=0, x-gzip;q=0.5"));
        assert!(accepts("br, x-gzip; q=0.001"));
    }

    #[test]
    fn write_response_coalesces_header_and_body_via_write_vectored() {
        struct RecordingWriter {
            out: Vec<u8>,
            vectored_calls: usize,
            write_calls: usize,
            max_chunk: usize,
        }

        impl Write for RecordingWriter {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.write_calls += 1;
                let n = buf.len().min(self.max_chunk);
                if let Some(chunk) = buf.get(..n) {
                    self.out.extend_from_slice(chunk);
                }
                Ok(n)
            }

            fn write_vectored(&mut self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
                self.vectored_calls += 1;
                let mut left = self.max_chunk;
                let mut total = 0usize;
                for s in bufs {
                    if left == 0 {
                        break;
                    }
                    let n = s.len().min(left);
                    if let Some(chunk) = s.get(..n) {
                        self.out.extend_from_slice(chunk);
                    }
                    total += n;
                    left -= n;
                }
                Ok(total)
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let mut single = RecordingWriter {
            out: Vec::new(),
            vectored_calls: 0,
            write_calls: 0,
            max_chunk: usize::MAX,
        };
        let res = write_response(&mut single, "200 OK", "text/plain", b"hello", false);
        assert!(res.is_ok());
        assert_eq!(single.vectored_calls, 1);
        assert_eq!(single.write_calls, 0);
        assert!(single.out.ends_with(b"\r\n\r\nhello"));

        let mut partial = RecordingWriter {
            out: Vec::new(),
            vectored_calls: 0,
            write_calls: 0,
            max_chunk: 7,
        };
        let res = write_response(&mut partial, "200 OK", "text/plain", b"hello world", true);
        assert!(res.is_ok());
        assert!(partial.vectored_calls >= 1);
        assert!(partial.out.ends_with(b"\r\n\r\nhello world"));
        assert!(String::from_utf8_lossy(&partial.out).contains("Content-Encoding: gzip\r\n"));
    }
}
