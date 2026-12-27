//! HTTP chunked transfer-encoding framing and decoding helpers for UPnP replies.

pub(super) fn find(h: &[u8], n: &[u8]) -> Option<usize> {
    h.windows(n.len()).position(|w| w == n)
}

/// Decodes a `Transfer-Encoding: chunked` body (stopping cleanly on truncation or bad input).
pub(super) fn dechunk(mut b: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(i) = find(b, b"\r\n") {
        let line = String::from_utf8_lossy(&b[..i]);
        let Ok(size) = usize::from_str_radix(line.split(';').next().unwrap_or("").trim(), 16)
        else {
            break;
        };
        b = &b[i + 2..];
        if size == 0 || size > b.len() {
            out.extend_from_slice(&b[..size.min(b.len())]);
            break;
        }
        out.extend_from_slice(&b[..size]);
        b = b.get(size + 2..).unwrap_or(&[]);
    }
    out
}

/// Whether a `Transfer-Encoding: chunked` body (starting after `\r\n\r\n`) contains a
/// complete sequence of chunks ending with the `0`-length terminator and optional trailers.
pub(super) fn chunked_complete(mut b: &[u8]) -> bool {
    loop {
        let Some(i) = find(b, b"\r\n") else {
            return false;
        };
        let line = String::from_utf8_lossy(&b[..i]);
        let size_str = line.split(';').next().unwrap_or("").trim();
        let Ok(size) = usize::from_str_radix(size_str, 16) else {
            return false;
        };
        b = &b[i + 2..];
        if size == 0 {
            // Either no trailers (`\r\n`) or trailer header lines terminated by `\r\n\r\n`.
            return b.starts_with(b"\r\n") || find(b, b"\r\n\r\n").is_some();
        }
        let Some(next) = size.checked_add(2) else {
            return false;
        };
        if b.len() < next || &b[size..next] != b"\r\n" {
            return false;
        }
        b = &b[next..];
    }
}
