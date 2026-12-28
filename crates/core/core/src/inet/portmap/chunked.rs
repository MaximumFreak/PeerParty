//! HTTP chunked transfer-encoding framing and decoding helpers for UPnP replies.

pub(super) fn find(h: &[u8], n: &[u8]) -> Option<usize> {
    h.windows(n.len()).position(|w| w == n)
}

pub(super) fn split_http(raw: &[u8]) -> Option<(std::borrow::Cow<'_, str>, &[u8])> {
    let (h, r) = raw.split_at_checked(find(raw, b"\r\n\r\n")?)?;
    Some((String::from_utf8_lossy(h), r.get(4..).unwrap_or(&[])))
}

/// Decodes a `Transfer-Encoding: chunked` body (stopping cleanly on truncation or bad input).
pub(super) fn dechunk(mut b: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(i) = find(b, b"\r\n") {
        let Some((hdr, rest)) = b.split_at_checked(i) else {
            break;
        };
        let line = String::from_utf8_lossy(hdr);
        let Ok(size) = usize::from_str_radix(line.split(';').next().unwrap_or("").trim(), 16)
        else {
            break;
        };
        let Some(after) = rest.get(2..) else { break };
        b = after;
        if size == 0 || size > b.len() {
            out.extend_from_slice(b.get(..size.min(b.len())).unwrap_or(b));
            break;
        }
        if let Some(chunk) = b.get(..size) {
            out.extend_from_slice(chunk);
        }
        b = b.get(size.saturating_add(2)..).unwrap_or(&[]);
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
        let Some((hdr, rest)) = b.split_at_checked(i) else {
            return false;
        };
        let line = String::from_utf8_lossy(hdr);
        let size_str = line.split(';').next().unwrap_or("").trim();
        let Ok(size) = usize::from_str_radix(size_str, 16) else {
            return false;
        };
        let Some(after) = rest.get(2..) else {
            return false;
        };
        b = after;
        if size == 0 {
            // Either no trailers (`\r\n`) or trailer header lines terminated by `\r\n\r\n`.
            return b.starts_with(b"\r\n") || find(b, b"\r\n\r\n").is_some();
        }
        let Some(next) = size.checked_add(2) else {
            return false;
        };
        if b.get(size..next) != Some(b"\r\n".as_slice()) {
            return false;
        }
        b = b.get(next..).unwrap_or(&[]);
    }
}
