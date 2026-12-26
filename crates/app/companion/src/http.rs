//! Minimal HTTP/1.1 request parser and static asset responder for the Companion Screen
//! web receiver, PWA manifest, and RFC 6455 WebSocket upgrade endpoint.

use std::collections::HashMap;
use std::io::{self, Read, Write};

use crate::ws;

/// Maximum size of an HTTP/1.1 request header block (prevents slowloris / memory DoS).
const MAX_HTTP_HEADER_BYTES: usize = 8 * 1024;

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
        self.header("accept-encoding")
            .is_some_and(|v| v.to_ascii_lowercase().contains("gzip"))
    }
}

/// Reads and parses a single HTTP/1.1 request header block from `stream`.
pub fn read_request<R: Read>(stream: &mut R) -> io::Result<HttpRequest> {
    let mut raw = Vec::with_capacity(1024);
    let mut byte = [0u8; 1];
    loop {
        let n = stream.read(&mut byte)?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "connection closed before HTTP headers",
            ));
        }
        raw.push(byte[0]);
        if raw.ends_with(b"\r\n\r\n") {
            break;
        }
        if raw.len() > MAX_HTTP_HEADER_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "HTTP header too large",
            ));
        }
    }
    let header_end = raw.len().saturating_sub(4);
    let text = std::str::from_utf8(&raw[..header_end])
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
    stream.write_all(hdr.as_bytes())?;
    stream.write_all(body)?;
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
        crc = (crc >> 8) ^ CRC32_TABLE[idx];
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
        let req = read_request(&mut cur).expect("parse");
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
}
