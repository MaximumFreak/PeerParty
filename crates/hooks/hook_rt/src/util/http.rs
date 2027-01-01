//! HTTP/1.1 message pieces both directions use: the local HTTPS server reading a game's
//! requests (https/server.rs) and the one client PeerParty runs (xboxlive/real.rs).

use std::io;

/// Minimal HTTP/1.1 request representation shared between `hook::https` and SDK route handlers.
#[derive(Clone, Debug)]
pub struct Request {
    /// HTTP method (for example `"GET"` or `"POST"`).
    pub method: String,
    /// Request target path (and optional query string).
    pub path: String,
    /// Raw request headers in wire order.
    pub headers: Vec<(String, String)>,
    /// Decoded request body bytes.
    pub body: Vec<u8>,
}

impl Request {
    /// Case-insensitive lookup for a request header.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Typed HTTP/1.1 response returned by stand-in route handlers without thread-local
/// header or binary-body side channels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpResponse {
    /// HTTP status code (for example `200`, `204`, or `404`).
    pub status: u16,
    /// Value for the `Content-Type` header, or `""` to omit it.
    pub content_type: &'static str,
    /// Additional response headers.
    pub headers: Vec<(String, String)>,
    /// Response body bytes.
    pub body: Vec<u8>,
}

impl HttpResponse {
    /// Builds a JSON response (`content_type` is empty for `204` or empty body).
    pub fn json(status: u16, body: impl Into<String>) -> Self {
        let body = body.into();
        let content_type = if status == 204 || body.is_empty() {
            ""
        } else {
            "application/json; charset=utf-8"
        };
        Self {
            status,
            content_type,
            headers: Vec::new(),
            body: body.into_bytes(),
        }
    }

    /// Builds a response with no body and no `Content-Type`.
    pub fn empty(status: u16) -> Self {
        Self {
            status,
            content_type: "",
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    /// Builds a raw binary response with an explicit `Content-Type`.
    pub fn binary(status: u16, content_type: &'static str, body: Vec<u8>) -> Self {
        Self {
            status,
            content_type,
            headers: Vec::new(),
            body,
        }
    }

    /// Appends a response header unless its name or value contains header-splitting characters.
    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        let name = name.into();
        let value = value.into();
        if !value.contains(['\r', '\n']) && !name.contains(['\r', '\n', ':']) {
            self.headers.push((name, value));
        }
        self
    }

    /// Case-insensitive lookup for a response header.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// Views the response body as UTF-8, or `""` if it is not valid UTF-8.
    pub fn body_str(&self) -> &str {
        std::str::from_utf8(&self.body).unwrap_or("")
    }
}

impl From<(u16, String)> for HttpResponse {
    fn from((status, body): (u16, String)) -> Self {
        Self::json(status, body)
    }
}

/// Where `needle` first starts in `hay`.
pub fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

fn bad(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why)
}

/// Maximum bytes accepted in a single chunk-size header line (including extensions).
const MAX_CHUNK_LINE: usize = 8 * 1024;
/// Maximum total bytes accepted across chunked trailer lines.
const MAX_TRAILERS: usize = 64 * 1024;

/// A chunked body (RFC 9112 section 7.1) decoded as its bytes arrive; trailers are
/// skipped. No more than `max` bytes of body are taken, and a chunk size is checked
/// against that before it's added to anything, so a size near the largest number can't
/// wrap round.
pub struct Dechunk {
    body: Vec<u8>,
    max: usize,
    /// Past the last chunk, in the trailers.
    trailers: bool,
    /// Total bytes consumed in trailer lines so endless trailers cannot loop forever.
    trailer_bytes: usize,
}

impl Dechunk {
    /// Creates a new decoder that accepts at most `max` bytes of decoded body.
    pub fn new(max: usize) -> Dechunk {
        Dechunk {
            body: Vec::new(),
            max,
            trailers: false,
            trailer_bytes: 0,
        }
    }

    /// Takes what it can from the front of `buf` (what it took is gone from it).
    /// Ok(true) once the body is whole; Ok(false) while it needs more; Err for a size
    /// that isn't one or a body past the limit.
    pub fn feed(&mut self, buf: &mut Vec<u8>) -> io::Result<bool> {
        let mut cursor = 0usize;
        let res = (|| {
            loop {
                let Some(rem) = buf.get(cursor..) else {
                    return Ok(false);
                };
                let Some(line) = find(rem, b"\r\n") else {
                    if self.trailers {
                        if self.trailer_bytes.saturating_add(rem.len()) > MAX_TRAILERS {
                            return Err(bad("trailers too big"));
                        }
                    } else if rem.len() > MAX_CHUNK_LINE {
                        return Err(bad("chunk size line too big"));
                    }
                    return Ok(false);
                };
                if self.trailers {
                    let line_bytes = line + 2;
                    cursor += line_bytes;
                    if line == 0 {
                        return Ok(true);
                    }
                    self.trailer_bytes = self.trailer_bytes.saturating_add(line_bytes);
                    if self.trailer_bytes > MAX_TRAILERS {
                        return Err(bad("trailers too big"));
                    }
                    continue;
                }
                if line > MAX_CHUNK_LINE {
                    return Err(bad("chunk size line too big"));
                }
                let text = rem
                    .get(..line)
                    .and_then(|s| std::str::from_utf8(s).ok())
                    .ok_or_else(|| bad("bad chunk size"))?;
                let size_hex = text.split(';').next().unwrap_or("").trim();
                if size_hex.is_empty() || !size_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(bad("bad chunk size"));
                }
                let size =
                    usize::from_str_radix(size_hex, 16).map_err(|_| bad("bad chunk size"))?;
                if size > self.max - self.body.len().min(self.max) {
                    return Err(bad("body too big"));
                }
                if size == 0 {
                    cursor += line + 2;
                    self.trailers = true;
                    continue;
                }
                // The size line, the data and its CRLF, all here before any of it is taken.
                let Some(end) = (line + 2)
                    .checked_add(size)
                    .filter(|e| e.checked_add(2).is_some())
                else {
                    return Err(bad("body too big"));
                };
                let Some(crlf) = rem.get(end..end + 2) else {
                    return Ok(false);
                };
                if crlf != b"\r\n" {
                    return Err(bad("missing chunk CRLF"));
                }
                let payload = rem.get(line + 2..end).ok_or_else(|| bad("body too big"))?;
                self.body.extend_from_slice(payload);
                cursor += end + 2;
            }
        })();
        if cursor == buf.len() {
            buf.clear();
        } else if cursor > 0 {
            buf.drain(..cursor);
        }
        res
    }

    /// The body so far.
    pub fn body(&self) -> &[u8] {
        &self.body
    }

    /// Consumes the decoder and returns the decoded body bytes.
    pub fn into_body(self) -> Vec<u8> {
        self.body
    }
}

/// The reason phrase for the statuses the stand-ins answer with.
pub fn reason(status: u16) -> &'static str {
    match status {
        100 => "Continue",
        101 => "Switching Protocols",
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        304 => "Not Modified",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        413 => "Payload Too Large",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Bad Request",
    }
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn decode_percent_inner(raw: &str, plus_as_space: bool) -> String {
    let bytes = raw.as_bytes();
    if !bytes.contains(&b'%') && (!plus_as_space || !bytes.contains(&b'+')) {
        return raw.to_string();
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        if b == b'%'
            && let (Some(&b1), Some(&b2)) = (bytes.get(i + 1), bytes.get(i + 2))
            && let (Some(hi), Some(lo)) = (hex_val(b1), hex_val(b2))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        if plus_as_space && b == b'+' {
            out.push(b' ');
        } else {
            out.push(b);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Percent-decodes a URL path segment or query value (preserves literal `+`, lossy UTF-8).
pub fn percent_decode(raw: &str) -> String {
    decode_percent_inner(raw, false)
}

fn is_clean_refusal_path(p: &str) -> bool {
    let bytes = p.as_bytes();
    let Some((&first, rest)) = bytes.split_first() else {
        return false;
    };
    if first != b'/' {
        return false;
    }
    if rest.is_empty() {
        return true;
    }
    if rest.last() == Some(&b'/') {
        return false;
    }
    let mut prev = b'/';
    for &b in rest {
        if matches!(b, b'%' | b'\\' | b';' | b'\0')
            || b.is_ascii_uppercase()
            || (prev == b'/' && b == b'/')
        {
            return false;
        }
        prev = b;
    }
    !bytes.contains(&b'.') || p.split('/').all(|seg| seg != "." && seg != "..")
}

/// Iteratively percent-decodes (up to 4 passes), converts `\` to `/`, strips matrix
/// parameters (`;...`), collapses `//`, resolves `.`/`..` dot-segments, and lowercases
/// `path`. Returns `(normalized_path, saw_nul)`.
pub fn normalize_refusal_path(path: &str) -> (String, bool) {
    let without_query = path.split(['?', '#']).next().unwrap_or(path);
    if is_clean_refusal_path(without_query) {
        return (without_query.to_string(), false);
    }
    let mut decoded = without_query.to_string();
    for _ in 0..4 {
        let next = percent_decode(&decoded);
        if next == decoded {
            break;
        }
        decoded = next;
    }
    let has_nul = decoded.contains('\0');
    let decoded_path = decoded.split(['?', '#']).next().unwrap_or(&decoded);
    let replaced = decoded_path.replace('\\', "/").to_ascii_lowercase();
    let mut resolved: Vec<&str> = Vec::new();
    for raw_seg in replaced.split('/') {
        let seg = raw_seg.split(';').next().unwrap_or(raw_seg);
        match seg {
            "" | "." => {}
            ".." => {
                resolved.pop();
            }
            other => resolved.push(other),
        }
    }
    (format!("/{}", resolved.join("/")), has_nul)
}

/// Writes a closed HTTP/1.1 JSON error response (e.g., `status = "403 Forbidden"`).
pub fn write_http_error<S: io::Write>(stream: &mut S, status: &str, body: &str) {
    let status = if status.bytes().any(|b| matches!(b, b'\r' | b'\n' | b'\0')) {
        "500 Internal Server Error"
    } else {
        status
    };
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

/// Decodes a `%XX` / `+` `application/x-www-form-urlencoded` component (lossy UTF-8).
pub fn url_decode(raw: &str) -> String {
    decode_percent_inner(raw, true)
}

/// Parses `application/x-www-form-urlencoded` or query-string pairs.
pub fn parse_form(raw: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for pair in raw.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        out.push((url_decode(k), url_decode(v)));
    }
    out
}

/// Splits `/path?query` into `(path, query_pairs)`.
pub fn split_path_query(target: &str) -> (&str, Vec<(String, String)>) {
    let (path, qs) = target.split_once('?').unwrap_or((target, ""));
    (path, parse_form(qs))
}

/// Returns the first value matching `key` (exact case) in a parsed query/form list.
pub fn query_one<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    pairs
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

/// Returns the first value matching `key` (ASCII case-insensitive) in a parsed query/form list.
pub fn query_one_ignore_case<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    pairs
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.as_str())
}

/// Returns all values matching `key` (exact case) in a parsed query/form list.
pub fn query_all<'a>(pairs: &'a [(String, String)], key: &str) -> Vec<&'a str> {
    pairs
        .iter()
        .filter(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn whole(bytes: &[u8], max: usize) -> io::Result<Option<(Vec<u8>, usize)>> {
        let mut buf = bytes.to_vec();
        let mut d = Dechunk::new(max);
        Ok(d.feed(&mut buf)?.then(|| (d.into_body(), buf.len())))
    }

    #[test]
    fn chunked_bodies_decode_with_extensions_and_trailers() {
        let b = b"3\r\nabc\r\n2;x=y\r\nde\r\n0\r\nTrailer: 1\r\n\r\nNEXT";
        assert_eq!(
            whole(b, 100).unwrap(),
            Some((b"abcde".to_vec(), 4)),
            "what follows is left"
        );
        // Byte by byte, as slowly as a socket may hand it over.
        let (mut d, mut buf) = (Dechunk::new(100), Vec::new());
        let mut done = false;
        for &c in &b[..b.len() - 4] {
            buf.push(c);
            assert!(!done);
            done = d.feed(&mut buf).unwrap();
        }
        assert!(done && d.body() == b"abcde" && buf.is_empty());
    }

    #[test]
    fn hostile_sizes_are_refused() {
        assert!(whole(b"zz\r\n", 100).is_err());
        assert!(whole(b"\xff\r\n", 100).is_err());
        assert!(
            whole(b"65\r\n", 100).is_err(),
            "past the limit before any data"
        );
        // Near the largest number: no sum wraps round.
        assert!(whole(format!("{:x}\r\nab\r\n", usize::MAX).as_bytes(), 100).is_err());
        assert!(
            whole(
                format!("{:x}\r\nab\r\n", usize::MAX - 1).as_bytes(),
                usize::MAX
            )
            .is_err()
        );
        assert!(
            whole(
                format!("{:x}\r\nab\r\n", usize::MAX / 2).as_bytes(),
                usize::MAX
            )
            .unwrap()
            .is_none()
        );
        assert!(
            whole(b"5\r\nab", 100).unwrap().is_none(),
            "waits for the rest"
        );
        // Many small chunks still can't pass the limit together.
        assert!(whole(&b"1\r\na\r\n".repeat(11), 10).is_err());
        // Missing chunk-data CRLF and signed hex sizes are rejected.
        assert!(whole(b"3\r\nabcXX0\r\n\r\n", 100).is_err());
        assert!(whole(b"+3\r\nabc\r\n0\r\n\r\n", 100).is_err());
        // Endless trailers hit the trailer byte cap even when drained line by line.
        let mut d = Dechunk::new(100);
        let mut buf = b"0\r\n".to_vec();
        assert!(!d.feed(&mut buf).unwrap());
        let line = b"X-Trailer: 0123456789abcdef\r\n";
        let mut failed = false;
        for _ in 0..(MAX_TRAILERS / line.len() + 2) {
            buf.extend_from_slice(line);
            if d.feed(&mut buf).is_err() {
                failed = true;
                break;
            }
        }
        assert!(failed, "excessive trailers must be rejected");
        // Unterminated oversized chunk-size or trailer lines are rejected before CRLF arrives.
        let mut d = Dechunk::new(100);
        let mut huge_line = vec![b'0'; MAX_CHUNK_LINE + 1];
        assert!(d.feed(&mut huge_line).is_err());

        let mut d = Dechunk::new(100);
        let mut buf = b"0\r\n".to_vec();
        assert!(!d.feed(&mut buf).unwrap());
        buf.resize(MAX_TRAILERS + 1, b'a');
        assert!(d.feed(&mut buf).is_err());
    }

    #[test]
    fn find_and_reasons() {
        assert_eq!(find(b"ab\r\n\r\ncd", b"\r\n\r\n"), Some(2));
        assert_eq!(find(b"ab", b"abc"), None);
        assert_eq!(reason(503), "Service Unavailable");
        assert_eq!(reason(299), "Bad Request");
    }

    #[test]
    fn http_response_constructors_and_header_sanitization() {
        let json = HttpResponse::json(200, r#"{"ok":true}"#)
            .with_header("ETag", "\"v1\"")
            .with_header("Bad\r\nName", "x")
            .with_header("Bad:Name", "x")
            .with_header("BadVal", "a\nb");
        assert_eq!(json.status, 200);
        assert_eq!(json.content_type, "application/json; charset=utf-8");
        assert_eq!(json.body_str(), r#"{"ok":true}"#);
        assert_eq!(json.header("etag"), Some("\"v1\""));
        assert_eq!(json.headers.len(), 1);

        let nc = HttpResponse::json(204, "ignored");
        assert_eq!(nc.content_type, "");
        let empty = HttpResponse::empty(503);
        assert_eq!(empty.status, 503);
        assert_eq!(empty.content_type, "");
        assert!(empty.body.is_empty());

        let bin = HttpResponse::binary(200, "application/octet-stream", vec![0xFF, 0x00]);
        assert_eq!(bin.content_type, "application/octet-stream");
        assert_eq!(bin.body, vec![0xFF, 0x00]);
        assert_eq!(bin.body_str(), "");

        let from_tuple = HttpResponse::from((201, "{}".to_string()));
        assert_eq!(from_tuple.status, 201);
        assert_eq!(from_tuple.content_type, "application/json; charset=utf-8");
    }

    #[test]
    fn percent_url_and_query_helpers_decode_consistently() {
        assert_eq!(percent_decode("a+b%20c%2F"), "a+b c/");
        assert_eq!(url_decode("a+b%20c%ZZ"), "a b c%ZZ");
        let (path, pairs) =
            split_path_query("/v2/user?ids=a&ids=b%20c&UserName=foo+bar&empty=&flag");
        assert_eq!(path, "/v2/user");
        assert_eq!(query_all(&pairs, "ids"), ["a", "b c"]);
        assert_eq!(query_one(&pairs, "UserName"), Some("foo bar"));
        assert_eq!(query_one(&pairs, "username"), None);
        assert_eq!(query_one_ignore_case(&pairs, "username"), Some("foo bar"));
        assert_eq!(query_one(&pairs, "empty"), Some(""));
        assert_eq!(query_one(&pairs, "flag"), Some(""));
    }

    #[test]
    fn normalize_refusal_path_decodes_traversal_and_backslashes() {
        assert_eq!(
            normalize_refusal_path("/%63ommerce"),
            ("/commerce".to_string(), false)
        );
        assert_eq!(
            normalize_refusal_path("/foo/../commerce"),
            ("/commerce".to_string(), false)
        );
        assert_eq!(
            normalize_refusal_path("/%2550ros"),
            ("/pros".to_string(), false)
        );
        assert_eq!(
            normalize_refusal_path(r"/v1\store\purchases"),
            ("/v1/store/purchases".to_string(), false)
        );
        assert_eq!(
            normalize_refusal_path("/v1/play/health/%252e%252e/%62illing;v=1?x=1#frag"),
            ("/v1/play/billing".to_string(), false)
        );
        assert_eq!(
            normalize_refusal_path("/v1/billing%00/status"),
            ("/v1/billing\0/status".to_string(), true)
        );
        assert_eq!(
            normalize_refusal_path("/a/./b//../c"),
            ("/a/c".to_string(), false)
        );
    }

    #[test]
    fn decode_percent_inner_fast_and_slow_paths() {
        assert_eq!(decode_percent_inner("", false), "");
        assert_eq!(decode_percent_inner("", true), "");
        let clean48 = "/api/v1/sessions/active/rooms/list/player-status";
        assert_eq!(clean48.len(), 48);
        assert_eq!(decode_percent_inner(clean48, false), clean48);
        assert_eq!(decode_percent_inner(clean48, true), clean48);
        assert_eq!(decode_percent_inner("/a+b", false), "/a+b");
        assert_eq!(decode_percent_inner("/a+b", true), "/a b");
        assert_eq!(decode_percent_inner("/a%20b+c", false), "/a b+c");
        assert_eq!(decode_percent_inner("/a%20b+c", true), "/a b c");
    }

    #[test]
    fn normalize_refusal_path_fast_path_and_edge_cases() {
        let clean48 = "/api/v1/sessions/active/rooms/list/player-status";
        assert!(is_clean_refusal_path(clean48));
        assert_eq!(
            normalize_refusal_path(clean48),
            (clean48.to_string(), false)
        );
        assert_eq!(
            normalize_refusal_path(&format!("{clean48}?foo=1#bar")),
            (clean48.to_string(), false)
        );
        assert!(is_clean_refusal_path("/"));
        assert_eq!(normalize_refusal_path("/"), ("/".to_string(), false));
        assert!(!is_clean_refusal_path(""));
        assert_eq!(normalize_refusal_path(""), ("/".to_string(), false));
        assert!(!is_clean_refusal_path("/a/"));
        assert_eq!(normalize_refusal_path("/a/"), ("/a".to_string(), false));
        assert!(is_clean_refusal_path("/a.b/c"));
        assert_eq!(
            normalize_refusal_path("/a.b/c"),
            ("/a.b/c".to_string(), false)
        );
        assert!(is_clean_refusal_path("/.foo/bar"));
        assert_eq!(
            normalize_refusal_path("/.foo/bar"),
            ("/.foo/bar".to_string(), false)
        );
        assert!(!is_clean_refusal_path("/a/./b"));
        assert_eq!(
            normalize_refusal_path("/a/./b"),
            ("/a/b".to_string(), false)
        );
        assert!(!is_clean_refusal_path("/a/../b"));
        assert_eq!(normalize_refusal_path("/a/../b"), ("/b".to_string(), false));
        assert!(!is_clean_refusal_path("/API//v1/./a/../b%20c"));
        assert_eq!(
            normalize_refusal_path("/API//v1/./a/../b%20c"),
            ("/api/v1/b c".to_string(), false)
        );
        assert!(!is_clean_refusal_path("/a;foo=1/b"));
        assert_eq!(
            normalize_refusal_path("/a;foo=1/b"),
            ("/a/b".to_string(), false)
        );
        assert!(!is_clean_refusal_path(r"/a\b"));
        assert_eq!(normalize_refusal_path(r"/a\b"), ("/a/b".to_string(), false));
        assert!(!is_clean_refusal_path("/a\0b"));
        assert_eq!(normalize_refusal_path("/a\0b"), ("/a\0b".to_string(), true));
        assert!(!is_clean_refusal_path("/Upper/Path"));
        assert_eq!(
            normalize_refusal_path("/Upper/Path"),
            ("/upper/path".to_string(), false)
        );
    }

    #[test]
    fn write_http_error_formats_valid_http_response() {
        let mut out = Vec::new();
        write_http_error(&mut out, "403 Forbidden", r#"{"error":"denied"}"#);
        let text = String::from_utf8(out).expect("utf8");
        assert!(text.starts_with("HTTP/1.1 403 Forbidden\r\n"));
        assert!(text.contains("Content-Type: application/json\r\n"));
        assert!(text.contains("Content-Length: 18\r\n"));
        assert!(text.ends_with("\r\n\r\n{\"error\":\"denied\"}"));

        for bad in [
            "403 Forbidden\r\nX-Injected: 1",
            "403 Forbidden\nX-Injected: 1",
            "403 Forbidden\0evil",
        ] {
            let mut out = Vec::new();
            write_http_error(&mut out, bad, "{}");
            let text = String::from_utf8(out).expect("utf8");
            assert!(
                text.starts_with("HTTP/1.1 500 Internal Server Error\r\n"),
                "bad={bad:?}, text={text:?}"
            );
            assert!(!text.contains("X-Injected"), "bad={bad:?}");
            assert!(!text.contains('\0'), "bad={bad:?}");
        }
    }

    #[test]
    fn dechunk_multi_chunk_and_partial_chunk_drains_cursor() {
        let mut d = Dechunk::new(64);
        let mut buf = b"5\r\nhello\r\n7\r\n wor".to_vec();
        assert!(matches!(d.feed(&mut buf), Ok(false)));
        assert_eq!(d.body(), b"hello");
        assert_eq!(buf, b"7\r\n wor");
        buf.extend_from_slice(b"ld!\r\n0\r\nX-End: 1\r\n\r\n");
        assert!(matches!(d.feed(&mut buf), Ok(true)));
        assert_eq!(d.into_body(), b"hello world!");
        assert!(buf.is_empty());
    }

    #[test]
    fn dechunk_boundary_hex_extensions_and_max_limits() {
        // Empty chunked body.
        assert_eq!(whole(b"0\r\n\r\n", 0).unwrap(), Some((Vec::new(), 0)));
        // Mixed-case hex, surrounding whitespace, and empty/multiple extensions.
        assert_eq!(
            whole(b" 0a ;ext=1;flag\r\n0123456789\r\n0\r\n\r\n", 10).unwrap(),
            Some((b"0123456789".to_vec(), 0))
        );
        // Exact max boundary succeeds; one byte over fails.
        assert_eq!(
            whole(b"4\r\nabcd\r\n0\r\n\r\n", 4).unwrap(),
            Some((b"abcd".to_vec(), 0))
        );
        assert!(whole(b"5\r\nabcde\r\n0\r\n\r\n", 4).is_err());
        // Chunk size line exactly at MAX_CHUNK_LINE with trailing CRLF is accepted; +1 rejected.
        let mut at_cap = vec![b'0'; 1];
        at_cap.push(b';');
        at_cap.resize(MAX_CHUNK_LINE, b'x');
        at_cap.extend_from_slice(b"\r\n\r\n");
        assert_eq!(whole(&at_cap, 16).unwrap(), Some((Vec::new(), 0)));

        let mut over_cap = vec![b'0'; 1];
        over_cap.push(b';');
        over_cap.resize(MAX_CHUNK_LINE + 1, b'x');
        over_cap.extend_from_slice(b"\r\n\r\n");
        assert!(whole(&over_cap, 16).is_err());
        // Empty chunk size line and whitespace-only size line are rejected.
        assert!(whole(b"\r\n", 16).is_err());
        assert!(whole(b"   \r\n", 16).is_err());
        assert!(whole(b"-1\r\n", 16).is_err());
    }

    #[test]
    fn percent_decode_and_normalize_refusal_path_adversarial_cases() {
        // Truncated trailing percent escapes stay literal.
        assert_eq!(percent_decode("abc%"), "abc%");
        assert_eq!(percent_decode("abc%2"), "abc%2");
        assert_eq!(url_decode("a+%2"), "a %2");
        // Invalid UTF-8 bytes are lossily replaced without panicking.
        let lossy = percent_decode("%FF%FE");
        assert!(lossy.contains('\u{FFFD}'));
        // Root-escaping dot segments clamp at "/".
        assert_eq!(
            normalize_refusal_path("/../../../../etc/passwd"),
            ("/etc/passwd".to_string(), false)
        );
        // More than 4 rounds of encoding stop at the 4-pass bound.
        // 5x encoded 'a' (%61): 1=%2561, 2=%252561, 3=%25252561, 4=%2525252561, 5=%252525252561
        let (norm, nul) = normalize_refusal_path("/%252525252561");
        assert!(!nul);
        assert_eq!(norm, "/%2561");
        // Encoded query/fragment delimiters split after decoding.
        assert_eq!(
            normalize_refusal_path("/v1/ok%3Fignored=1%23frag"),
            ("/v1/ok".to_string(), false)
        );
    }
}
