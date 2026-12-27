//! The JSON of the pipe to the launcher and of the services' REST bodies: the protocol
//! crate's (protocol/src/json.rs), where integers stay exact (`Json::U64` / `Json::Int`).
//! Read a number with `as_u64` / `as_i64` (ids, counts) or `as_f64` (any number), never by
//! matching `Json::Num`, which holds only fractions and exponents.

pub use peerparty_protocol::json::*;

/// Appends `s` as an RFC 8259 JSON-quoted string literal to `out`, escaping `"`, `\`,
/// `\b`, `\f`, `\n`, `\r`, `\t`, and remaining control characters `< 0x20` as `\u00xx`.
pub fn push_json_str(out: &mut String, s: &str) {
    use std::fmt::Write;
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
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
    }
}
