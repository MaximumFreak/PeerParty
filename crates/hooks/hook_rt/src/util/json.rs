//! The JSON of the pipe to the launcher and of the services' REST bodies: the protocol
//! crate's (protocol/src/json.rs), where integers stay exact (`Json::U64` / `Json::Int`).
//! Read a number with `as_u64` / `as_i64` (ids, counts) or `as_f64` (any number), never by
//! matching `Json::Num`, which holds only fractions and exponents.

pub use peerparty_protocol::json::{Json, MAX_DEPTH, ToJson};

/// Appends `s` as an RFC 8259 JSON-quoted string literal to `out`, escaping `"`, `\`,
/// `\b`, `\f`, `\n`, `\r`, `\t`, and remaining control characters `< 0x20` as `\u00xx`.
pub fn push_json_str(out: &mut String, s: &str) {
    out.push('"');
    let mut start = 0;
    for (i, &b) in s.as_bytes().iter().enumerate() {
        let esc = match b {
            b'"' => Some("\\\""),
            b'\\' => Some("\\\\"),
            0x08 => Some("\\b"),
            0x0c => Some("\\f"),
            b'\n' => Some("\\n"),
            b'\r' => Some("\\r"),
            b'\t' => Some("\\t"),
            0..=0x1f => None,
            _ => continue,
        };
        if start < i
            && let Some(seg) = s.get(start..i)
        {
            out.push_str(seg);
        }
        if let Some(e) = esc {
            out.push_str(e);
        } else {
            const HEX: &[u8; 16] = b"0123456789abcdef";
            out.push_str("\\u00");
            out.push(if b < 0x10 { '0' } else { '1' });
            if let Some(lo) = HEX.get((b & 0x0f) as usize).copied() {
                out.push(lo as char);
            }
        }
        start = i + 1;
    }
    if start < s.len()
        && let Some(seg) = s.get(start..)
    {
        out.push_str(seg);
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_json_str_escapes_control_chars_and_round_trips() {
        let mut out = String::new();
        let sample = "a\"b\\c\x08d\x0ce\nf\rg\th\0i\x1fj-é";
        push_json_str(&mut out, sample);
        assert_eq!(out, "\"a\\\"b\\\\c\\bd\\fe\\nf\\rg\\th\\u0000i\\u001fj-é\"");
        let parsed = Json::parse(&out).unwrap();
        assert_eq!(parsed.as_str(), Some(sample));

        let mut empty = String::new();
        push_json_str(&mut empty, "");
        assert_eq!(empty, "\"\"");

        let mut plain = String::new();
        push_json_str(&mut plain, "hello_world_0123456789");
        assert_eq!(plain, "\"hello_world_0123456789\"");

        let mut utf8 = String::new();
        let multi = "café-日本語-🦀";
        push_json_str(&mut utf8, multi);
        assert_eq!(utf8, format!("\"{multi}\""));
    }
}
