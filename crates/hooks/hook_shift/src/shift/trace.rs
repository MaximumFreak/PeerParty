//! Diagnostic tracing and redaction for Gearbox SHiFT requests and WebSocket frames.
//!
//! Logs enough structure (endpoints, safe headers, redacted request/response JSON shapes)
//! so a field log from a player's PC shows every route and payload shape a title uses,
//! without recording account tokens, passwords, cookies, tickets, emails, or store codes.

use crate::host::Request;
use crate::util::json::Json;

/// Maximum body bytes parsed or inspected when formatting a diagnostic line.
const INSPECT_MAX: usize = 64 * 1024;
/// Maximum recursion depth when redacting nested JSON values.
const MAX_REDACT_DEPTH: usize = 32;
/// Maximum preview characters logged for an unmatched (`gap:`) route body.
pub const GAP_BODY_MAX: usize = 1024;
/// Maximum preview characters logged when verbose SHiFT/HTTP tracing is enabled.
pub const TRACE_BODY_MAX: usize = 4096;

/// Headers whose values carry protocol metadata rather than secrets.
const SAFE_HEADER_VALUES: &[&str] = &[
    "content-type",
    "accept",
    "accept-encoding",
    "user-agent",
    "upgrade",
    "sec-websocket-protocol",
    "sec-websocket-version",
    "x-shift-platform",
    "x-shift-title",
    "x-shift-version",
    "x-spark-platform",
    "x-spark-title",
    "x-spark-version",
];

/// Header or key substrings whose values must always be redacted.
const SENSITIVE_KEYS: &[&str] = &[
    "password",
    "passwd",
    "secret",
    "token",
    "ticket",
    "cookie",
    "email",
    "authorization",
    "api_key",
    "apikey",
    "private_key",
    "credential",
    "jwt",
    "redeem",
    "pin",
];

/// Whether verbose SHiFT request/response body tracing is enabled.
pub fn enabled() -> bool {
    let c = crate::config::HookConfig::global();
    c.log.shift_trace || c.log.http_trace || c.log.xbl_trace
}

fn is_sensitive_key(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    SENSITIVE_KEYS.iter().any(|k| lower.contains(k))
        || lower == "code"
        || lower.ends_with("_code")
        || lower == "key"
        || lower.ends_with("_key")
}

/// Summarises a request's headers: safe metadata headers keep their values; all other
/// header names are listed without values so custom headers are still visible in logs.
pub fn safe_headers(req: &Request) -> String {
    let mut parts = Vec::new();
    for (k, v) in req.headers.iter().take(32) {
        let lower = k.to_ascii_lowercase();
        if lower == "host" || lower == "content-length" || lower == "connection" {
            continue;
        }
        if !is_sensitive_key(&lower) && SAFE_HEADER_VALUES.contains(&lower.as_str()) {
            let clean = truncate(&sanitize_inline(v), 120);
            parts.push(format!("{k}={clean}"));
        } else {
            parts.push(k.clone());
        }
    }
    parts.join(", ")
}

/// Keeps the path and query parameter names while redacting sensitive query parameter values.
pub fn redact_path(path: &str) -> String {
    let Some((base, query)) = path.split_once('?') else {
        return truncate(&sanitize_inline(path), 512);
    };
    let mut out = sanitize_inline(base);
    out.push('?');
    for (i, pair) in query.split('&').take(32).enumerate() {
        if i > 0 {
            out.push('&');
        }
        match pair.split_once('=') {
            Some((k, _)) if is_sensitive_key(k) => {
                out.push_str(&sanitize_inline(k));
                out.push_str("=[redacted]");
            }
            Some((k, v)) => {
                out.push_str(&sanitize_inline(k));
                out.push('=');
                out.push_str(&truncate(&sanitize_inline(v), 96));
            }
            None => out.push_str(&truncate(&sanitize_inline(pair), 96)),
        }
    }
    truncate(&out, 512)
}

/// Collapses query strings and variable ID segments so `log::throttled_key` groups
/// repeated calls to the same route without unbounded key growth.
pub fn path_shape(path: &str) -> String {
    let base = path.split('?').next().unwrap_or(path);
    let mut out = String::new();
    for seg in base.split('/').take(16) {
        if seg.is_empty() {
            continue;
        }
        out.push('/');
        if looks_like_id(seg) {
            out.push_str("<id>");
        } else {
            out.push_str(&seg.to_ascii_lowercase());
        }
    }
    if out.is_empty() {
        out.push('/');
    }
    out
}

fn looks_like_id(seg: &str) -> bool {
    if seg.len() >= 16 && seg.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
        return true;
    }
    if seg.len() >= 6 && seg.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    false
}

/// Redacts sensitive JSON fields (or plain-text token/email pairs) and bounds the output.
pub fn redact_body(bytes: &[u8], max_chars: usize) -> String {
    if bytes.is_empty() || max_chars == 0 {
        return String::new();
    }
    let slice = &bytes[..bytes.len().min(INSPECT_MAX)];
    if let Ok(text) = std::str::from_utf8(slice) {
        let trimmed = text.trim();
        if (trimmed.starts_with('{') || trimmed.starts_with('['))
            && let Some(val) = Json::parse(trimmed)
        {
            let cleaned = redact_json(&val, 0);
            let rendered = sanitize_inline(&cleaned.to_string());
            return truncate(&rendered, max_chars);
        }
        return truncate(&redact_plain(trimmed), max_chars);
    }
    truncate(&format_binary_preview(slice, bytes.len()), max_chars)
}

const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";

fn format_binary_preview(slice: &[u8], total_len: usize) -> String {
    use std::fmt::Write as _;
    let hex_len = slice.len().min(64);
    let mut out = String::with_capacity(24 + hex_len * 2);
    let _ = write!(out, "<binary {total_len} bytes: ");
    for &b in &slice[..hex_len] {
        out.push(HEX_LOWER[(b >> 4) as usize] as char);
        out.push(HEX_LOWER[(b & 0x0f) as usize] as char);
    }
    out.push('>');
    out
}

fn redact_json(val: &Json, depth: usize) -> Json {
    if depth >= MAX_REDACT_DEPTH {
        return Json::str("[max-depth]");
    }
    match val {
        Json::Obj(pairs) => Json::Obj(
            pairs
                .iter()
                .take(128)
                .map(|(k, v)| {
                    if is_sensitive_key(k) {
                        (k.clone(), Json::str("[redacted]"))
                    } else {
                        (k.clone(), redact_json(v, depth + 1))
                    }
                })
                .collect(),
        ),
        Json::Arr(items) => Json::Arr(
            items
                .iter()
                .take(64)
                .map(|v| redact_json(v, depth + 1))
                .collect(),
        ),
        Json::Str(s) => Json::Str(truncate(&redact_plain(s), 256)),
        other => other.clone(),
    }
}

/// Redacts inline `key=value` / `Bearer ...` patterns in non-JSON strings.
fn redact_plain(text: &str) -> String {
    let mut out = Vec::new();
    let clean = sanitize_inline(text);
    for token in clean.split_whitespace().take(128) {
        if let Some((k, _)) = token.split_once('=')
            && is_sensitive_key(k)
        {
            out.push(format!("{k}=[redacted]"));
            continue;
        }
        if let Some(prev) = out.last()
            && (prev.eq_ignore_ascii_case("bearer") || prev.eq_ignore_ascii_case("basic"))
        {
            out.push("[redacted]".to_string());
            continue;
        }
        out.push(token.to_string());
    }
    out.join(" ")
}

fn sanitize_inline(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c == '\r' || c == '\n' || c == '\t' {
                ' '
            } else if c.is_control() {
                '?'
            } else {
                c
            }
        })
        .collect()
}

/// Truncates `s` to at most `max_chars` Unicode scalar values, appending `...` if cut.
pub fn truncate(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let kept: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{kept}...")
    } else {
        kept
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_sensitive_json_fields_and_keeps_protocol_structure() {
        let body = br#"{"platform":"steam","title":"testtitle","access_token":"secret-tok","nested":{"email":"a@b.test","session_id":"abc-123","password":"pw"}}"#;
        let out = redact_body(body, 1024);
        assert!(out.contains("\"platform\":\"steam\""));
        assert!(out.contains("\"session_id\":\"abc-123\""));
        assert!(out.contains("\"access_token\":\"[redacted]\""));
        assert!(out.contains("\"email\":\"[redacted]\""));
        assert!(out.contains("\"password\":\"[redacted]\""));
        assert!(!out.contains("secret-tok"));
        assert!(!out.contains("a@b.test"));
    }

    #[test]
    fn redacts_sensitive_headers_and_query_params() {
        let req = Request {
            method: "POST".into(),
            path: "/v2/auth?platform=steam&access_token=xyz&code=12345".into(),
            headers: vec![
                ("Host".into(), "account.services.gearboxsoftware.com".into()),
                ("Content-Type".into(), "application/json".into()),
                ("Authorization".into(), "Bearer supersecret".into()),
                ("X-Shift-Custom".into(), "val".into()),
            ],
            body: Vec::new(),
        };
        let hdrs = safe_headers(&req);
        assert!(hdrs.contains("Content-Type=application/json"));
        assert!(hdrs.contains("Authorization"));
        assert!(!hdrs.contains("supersecret"));
        assert!(hdrs.contains("X-Shift-Custom"));
        assert!(!hdrs.contains("val"));

        let path = redact_path(&req.path);
        assert!(path.contains("platform=steam"));
        assert!(path.contains("access_token=[redacted]"));
        assert!(path.contains("code=[redacted]"));
        assert!(!path.contains("xyz"));

        let dirty = redact_path("/v1/a\nb\rc?tok\nen=1&ok=2");
        assert!(!dirty.contains('\n') && !dirty.contains('\r'));
    }

    #[test]
    fn path_shape_collapses_ids_and_queries() {
        assert_eq!(
            path_shape("/v2/sessions/550e8400-e29b-41d4-a716-446655440000/members?x=1"),
            "/v2/sessions/<id>/members"
        );
        assert_eq!(
            path_shape("/v1/users/123456789/friends"),
            "/v1/users/<id>/friends"
        );
    }

    #[test]
    fn redact_body_handles_binary_and_truncation() {
        let bin = [0xff, 0xfe, 0x00, 0x01];
        assert!(redact_body(&bin, 64).starts_with("<binary 4 bytes: fffe0001>"));
        assert_eq!(truncate("abcdef", 3), "abc...");
        assert_eq!(truncate("abc", 3), "abc");
    }

    #[test]
    fn format_binary_preview_matches_legacy_hex_format() {
        let legacy = |slice: &[u8], total_len: usize| {
            let hex_len = slice.len().min(64);
            let hex: String = slice[..hex_len]
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            format!("<binary {total_len} bytes: {hex}>")
        };
        let long: Vec<u8> = (0x80u8..=0xff).collect();
        for (slice, total) in [
            (&[][..], 0usize),
            (&[0x00, 0x0a, 0x1f, 0xff][..], 4),
            (&long[..64], 64),
            (&long[..], 128),
        ] {
            assert_eq!(format_binary_preview(slice, total), legacy(slice, total));
        }
        assert_eq!(redact_body(&long, 256), legacy(&long, 128));
        assert_eq!(redact_body(&long, 16), "<binary 128 byte...");
    }
}
