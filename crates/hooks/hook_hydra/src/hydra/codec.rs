//! Big-endian Hydra binary wire codec (`application/x-ag-binary`) and Realtime
//! WebSocket binary framing (`0x06` push notifications and handshake token parsing).

use crate::util::encoding::{base64, base64_decode};
use crate::util::json::Json;

/// Maximum recursion depth accepted when decoding untrusted Hydra binary payloads.
const MAX_DEPTH: usize = 64;
/// Maximum elements in a single decoded Hydra array or map.
const MAX_COLLECTION: usize = 65_536;
/// Maximum bytes in a single decoded Hydra string or byte buffer.
const MAX_BYTES: usize = 4 * 1024 * 1024;

/// Hydra binary type tags (big-endian wire format).
mod tag {
    pub const ZERO: u8 = 0x00;
    pub const NULL: u8 = 0x01;
    pub const TRUE: u8 = 0x02;
    pub const FALSE: u8 = 0x03;
    pub const WS_FRAME: u8 = 0x06;
    pub const INT8: u8 = 0x10;
    pub const UINT8: u8 = 0x11;
    pub const INT16: u8 = 0x12;
    pub const UINT16: u8 = 0x13;
    pub const INT32: u8 = 0x14;
    pub const UINT32: u8 = 0x15;
    pub const INT64: u8 = 0x16;
    pub const UINT64: u8 = 0x17;
    pub const FLOAT32: u8 = 0x20;
    pub const FLOAT64: u8 = 0x21;
    pub const CHAR8: u8 = 0x30;
    pub const CHAR16: u8 = 0x31;
    pub const CHAR32: u8 = 0x32;
    pub const BYTES8: u8 = 0x33;
    pub const BYTES16: u8 = 0x34;
    pub const BYTES32: u8 = 0x35;
    pub const BIGINT: u8 = 0x36;
    pub const DATE: u8 = 0x40;
    pub const ARRAY8: u8 = 0x50;
    pub const ARRAY16: u8 = 0x51;
    pub const ARRAY32: u8 = 0x52;
    pub const ARRAY64: u8 = 0x53;
    pub const MAP8: u8 = 0x60;
    pub const MAP16: u8 = 0x61;
    pub const MAP32: u8 = 0x62;
    pub const MAP64: u8 = 0x63;
    pub const COMPRESSED: u8 = 0x67;
    pub const LOCALIZATION: u8 = 0x68;
    pub const CALENDAR: u8 = 0x69;
    pub const FILE_REFERENCE: u8 = 0x70;
    pub const STORE_ENABLED: u8 = 0x71;
}

/// Encodes a [`Json`] value into Hydra's big-endian binary format (`application/x-ag-binary`).
pub fn encode_value(val: &Json) -> Vec<u8> {
    let mut out = Vec::with_capacity(256);
    encode_into(val, &mut out, 0);
    out
}

/// Wraps a [`Json`] notification in Hydra's Realtime WebSocket push frame
/// (`0x06` + `u16 BE payload_len` + Hydra-encoded payload). Returns `None` if the
/// encoded payload exceeds 65,535 bytes.
pub fn encode_ws_push(val: &Json) -> Option<Vec<u8>> {
    let body = encode_value(val);
    let len = u16::try_from(body.len()).ok()?;
    let mut framed = Vec::with_capacity(3 + body.len());
    framed.push(tag::WS_FRAME);
    framed.extend_from_slice(&len.to_be_bytes());
    framed.extend_from_slice(&body);
    Some(framed)
}

/// Extracts the UTF-8 session token from a Hydra Realtime WebSocket client's initial
/// binary handshake frame (u16 BE length at offset `0x13..0x15`, token at `0x15..`).
pub fn decode_ws_handshake_token(frame: &[u8]) -> Option<String> {
    if frame.len() < 0x15 {
        return None;
    }
    let len = u16::from_be_bytes([frame[0x13], frame[0x14]]) as usize;
    if len == 0 || len > 4096 || 0x15 + len > frame.len() {
        return None;
    }
    std::str::from_utf8(&frame[0x15..0x15 + len])
        .ok()
        .map(str::to_string)
}

fn encode_into(val: &Json, out: &mut Vec<u8>, depth: usize) {
    if depth >= MAX_DEPTH {
        out.push(tag::NULL);
        return;
    }
    match val {
        Json::Null => out.push(tag::NULL),
        Json::Bool(true) => out.push(tag::TRUE),
        Json::Bool(false) => out.push(tag::FALSE),
        Json::Int(n) => {
            if *n < 0 {
                out.push(tag::INT64);
                out.extend_from_slice(&n.to_be_bytes());
            } else {
                encode_u64(*n as u64, out);
            }
        }
        Json::U64(n) => encode_u64(*n, out),
        Json::Num(f) => {
            out.push(tag::FLOAT64);
            out.extend_from_slice(&f.to_be_bytes());
        }
        Json::Str(s) => encode_str(s, out),
        Json::Arr(items) => {
            encode_array_len(items.len(), out);
            for item in items {
                encode_into(item, out, depth + 1);
            }
        }
        Json::Obj(pairs) => {
            // Check special single-key Hydra type wrappers.
            if pairs.len() == 1 {
                let (k, v) = &pairs[0];
                if k == "_hydra_unix_date"
                    && let Some(secs) = v.as_u64()
                {
                    let s32 = u32::try_from(secs).unwrap_or(u32::MAX);
                    out.push(tag::DATE);
                    out.extend_from_slice(&s32.to_be_bytes());
                    return;
                }
                if k == "_hydra_double"
                    && let Some(f) = v.as_f64()
                {
                    out.push(tag::FLOAT64);
                    out.extend_from_slice(&f.to_be_bytes());
                    return;
                }
                if k == "_hydra_bytes_b64"
                    && let Some(b64) = v.as_str()
                    && let Some(bytes) = base64_decode(b64)
                {
                    encode_bytes(&bytes, out);
                    return;
                }
            }
            encode_map_len(pairs.len(), out);
            for (k, v) in pairs {
                encode_str(k, out);
                encode_into(v, out, depth + 1);
            }
        }
    }
}

fn encode_u64(n: u64, out: &mut Vec<u8>) {
    if n <= u64::from(u8::MAX) {
        out.push(tag::UINT8);
        out.push(n as u8);
    } else if n <= u64::from(u16::MAX) {
        out.push(tag::UINT16);
        out.extend_from_slice(&(n as u16).to_be_bytes());
    } else if n <= u64::from(u32::MAX) {
        out.push(tag::UINT32);
        out.extend_from_slice(&(n as u32).to_be_bytes());
    } else {
        out.push(tag::UINT64);
        out.extend_from_slice(&n.to_be_bytes());
    }
}

fn encode_str(s: &str, out: &mut Vec<u8>) {
    let bytes = s.as_bytes();
    let len = bytes.len();
    if let Ok(n) = u8::try_from(len) {
        out.push(tag::CHAR8);
        out.push(n);
    } else if let Ok(n) = u16::try_from(len) {
        out.push(tag::CHAR16);
        out.extend_from_slice(&n.to_be_bytes());
    } else {
        let n = u32::try_from(len).unwrap_or(u32::MAX);
        out.push(tag::CHAR32);
        out.extend_from_slice(&n.to_be_bytes());
    }
    out.extend_from_slice(bytes);
}

fn encode_bytes(bytes: &[u8], out: &mut Vec<u8>) {
    let len = bytes.len();
    if let Ok(n) = u8::try_from(len) {
        out.push(tag::BYTES8);
        out.push(n);
    } else if let Ok(n) = u16::try_from(len) {
        out.push(tag::BYTES16);
        out.extend_from_slice(&n.to_be_bytes());
    } else {
        let n = u32::try_from(len).unwrap_or(u32::MAX);
        out.push(tag::BYTES32);
        out.extend_from_slice(&n.to_be_bytes());
    }
    out.extend_from_slice(bytes);
}

fn encode_array_len(len: usize, out: &mut Vec<u8>) {
    if let Ok(n) = u8::try_from(len) {
        out.push(tag::ARRAY8);
        out.push(n);
    } else if let Ok(n) = u16::try_from(len) {
        out.push(tag::ARRAY16);
        out.extend_from_slice(&n.to_be_bytes());
    } else {
        let n = u32::try_from(len).unwrap_or(u32::MAX);
        out.push(tag::ARRAY32);
        out.extend_from_slice(&n.to_be_bytes());
    }
}

fn encode_map_len(len: usize, out: &mut Vec<u8>) {
    if let Ok(n) = u8::try_from(len) {
        out.push(tag::MAP8);
        out.push(n);
    } else if let Ok(n) = u16::try_from(len) {
        out.push(tag::MAP16);
        out.extend_from_slice(&n.to_be_bytes());
    } else {
        let n = u32::try_from(len).unwrap_or(u32::MAX);
        out.push(tag::MAP32);
        out.extend_from_slice(&n.to_be_bytes());
    }
}

/// Decodes a Hydra binary payload (`application/x-ag-binary`) into a [`Json`] value.
pub fn decode_value(data: &[u8]) -> Option<Json> {
    if data.is_empty() {
        return Some(Json::obj(vec![]));
    }
    let mut pos = 0usize;
    decode_at(data, &mut pos, 0)
}

fn read_bytes<'a>(data: &'a [u8], pos: &mut usize, n: usize) -> Option<&'a [u8]> {
    let end = pos.checked_add(n)?;
    if end > data.len() {
        return None;
    }
    let slice = &data[*pos..end];
    *pos = end;
    Some(slice)
}

fn read_u8(data: &[u8], pos: &mut usize) -> Option<u8> {
    Some(read_bytes(data, pos, 1)?[0])
}

fn read_u16(data: &[u8], pos: &mut usize) -> Option<u16> {
    let b = read_bytes(data, pos, 2)?;
    Some(u16::from_be_bytes([b[0], b[1]]))
}

fn read_u32(data: &[u8], pos: &mut usize) -> Option<u32> {
    let b = read_bytes(data, pos, 4)?;
    Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

fn read_u64(data: &[u8], pos: &mut usize) -> Option<u64> {
    let b = read_bytes(data, pos, 8)?;
    Some(u64::from_be_bytes([
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
    ]))
}

fn decode_at(data: &[u8], pos: &mut usize, depth: usize) -> Option<Json> {
    if depth >= MAX_DEPTH {
        return None;
    }
    let t = read_u8(data, pos)?;
    match t {
        tag::ZERO => Some(Json::U64(0)),
        tag::NULL => Some(Json::Null),
        tag::TRUE => Some(Json::Bool(true)),
        tag::FALSE => Some(Json::Bool(false)),
        tag::WS_FRAME => {
            let len = read_u16(data, pos)? as usize;
            let inner = read_bytes(data, pos, len)?;
            let mut inner_pos = 0;
            decode_at(inner, &mut inner_pos, depth + 1)
        }
        tag::INT8 => Some(Json::Int(i64::from(read_u8(data, pos)? as i8))),
        tag::UINT8 => Some(Json::U64(u64::from(read_u8(data, pos)?))),
        tag::INT16 => Some(Json::Int(i64::from(read_u16(data, pos)? as i16))),
        tag::UINT16 => Some(Json::U64(u64::from(read_u16(data, pos)?))),
        tag::INT32 => Some(Json::Int(i64::from(read_u32(data, pos)? as i32))),
        tag::UINT32 => Some(Json::U64(u64::from(read_u32(data, pos)?))),
        tag::INT64 => Some(Json::Int(read_u64(data, pos)? as i64)),
        tag::UINT64 | tag::BIGINT => Some(Json::U64(read_u64(data, pos)?)),
        tag::FLOAT32 => {
            let bits = read_u32(data, pos)?;
            let f = f64::from(f32::from_bits(bits));
            Some(if f.is_finite() {
                Json::Num(f)
            } else {
                Json::Null
            })
        }
        tag::FLOAT64 => {
            let bits = read_u64(data, pos)?;
            let f = f64::from_bits(bits);
            Some(if f.is_finite() {
                Json::Num(f)
            } else {
                Json::Null
            })
        }
        tag::CHAR8 => {
            let n = read_u8(data, pos)? as usize;
            decode_str(data, pos, n)
        }
        tag::CHAR16 => {
            let n = read_u16(data, pos)? as usize;
            decode_str(data, pos, n)
        }
        tag::CHAR32 => {
            let n = read_u32(data, pos)? as usize;
            decode_str(data, pos, n)
        }
        tag::BYTES8 => {
            let n = read_u8(data, pos)? as usize;
            decode_bin(data, pos, n)
        }
        tag::BYTES16 => {
            let n = read_u16(data, pos)? as usize;
            decode_bin(data, pos, n)
        }
        tag::BYTES32 => {
            let n = read_u32(data, pos)? as usize;
            decode_bin(data, pos, n)
        }
        tag::DATE => {
            let secs = read_u32(data, pos)?;
            Some(Json::obj(vec![(
                "_hydra_unix_date",
                Json::U64(u64::from(secs)),
            )]))
        }
        tag::ARRAY8 => {
            let n = read_u8(data, pos)? as usize;
            decode_array(data, pos, n, depth + 1)
        }
        tag::ARRAY16 => {
            let n = read_u16(data, pos)? as usize;
            decode_array(data, pos, n, depth + 1)
        }
        tag::ARRAY32 => {
            let n = read_u32(data, pos)? as usize;
            decode_array(data, pos, n, depth + 1)
        }
        tag::ARRAY64 => {
            let n = usize::try_from(read_u64(data, pos)?).ok()?;
            decode_array(data, pos, n, depth + 1)
        }
        tag::MAP8 => {
            let n = read_u8(data, pos)? as usize;
            decode_map(data, pos, n, depth + 1)
        }
        tag::MAP16 => {
            let n = read_u16(data, pos)? as usize;
            decode_map(data, pos, n, depth + 1)
        }
        tag::MAP32 => {
            let n = read_u32(data, pos)? as usize;
            decode_map(data, pos, n, depth + 1)
        }
        tag::MAP64 => {
            let n = usize::try_from(read_u64(data, pos)?).ok()?;
            decode_map(data, pos, n, depth + 1)
        }
        tag::COMPRESSED => {
            let fmt = read_u8(data, pos)?;
            if fmt != 0 {
                return None;
            }
            let inner = decode_at(data, pos, depth + 1)?;
            Some(inner)
        }
        tag::LOCALIZATION => decode_tuple(data, pos, 4, depth + 1),
        tag::CALENDAR => decode_tuple(data, pos, 2, depth + 1),
        tag::FILE_REFERENCE | tag::STORE_ENABLED => decode_tuple(data, pos, 3, depth + 1),
        _ => None,
    }
}

fn decode_str(data: &[u8], pos: &mut usize, len: usize) -> Option<Json> {
    if len > MAX_BYTES {
        return None;
    }
    let raw = read_bytes(data, pos, len)?;
    Some(Json::Str(String::from_utf8_lossy(raw).into_owned()))
}

fn decode_bin(data: &[u8], pos: &mut usize, len: usize) -> Option<Json> {
    if len > MAX_BYTES {
        return None;
    }
    let raw = read_bytes(data, pos, len)?;
    Some(Json::obj(vec![(
        "_hydra_bytes_b64",
        Json::Str(base64(raw)),
    )]))
}

fn decode_array(data: &[u8], pos: &mut usize, count: usize, depth: usize) -> Option<Json> {
    if count > MAX_COLLECTION {
        return None;
    }
    let mut out = Vec::with_capacity(count.min(256));
    for _ in 0..count {
        out.push(decode_at(data, pos, depth)?);
    }
    Some(Json::Arr(out))
}

fn decode_map(data: &[u8], pos: &mut usize, count: usize, depth: usize) -> Option<Json> {
    if count > MAX_COLLECTION {
        return None;
    }
    let mut out = Vec::with_capacity(count.min(64));
    for _ in 0..count {
        let key_val = decode_at(data, pos, depth)?;
        let key = match key_val {
            Json::Str(s) => s,
            Json::U64(n) => n.to_string(),
            Json::Int(n) => n.to_string(),
            other => other.to_string(),
        };
        let val = decode_at(data, pos, depth)?;
        out.push((key, val));
    }
    Some(Json::Obj(out))
}

fn decode_tuple(data: &[u8], pos: &mut usize, n: usize, depth: usize) -> Option<Json> {
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        out.push(decode_at(data, pos, depth)?);
    }
    Some(Json::Arr(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_primitives_arrays_maps_dates_and_doubles() {
        let doc = Json::obj(vec![
            ("null_v", Json::Null),
            ("t", Json::Bool(true)),
            ("f", Json::Bool(false)),
            ("small", Json::U64(42)),
            ("med", Json::U64(1000)),
            ("big", Json::U64(100_000)),
            ("huge", Json::U64(5_000_000_000)),
            ("neg", Json::Int(-987_654)),
            ("flt", Json::Num(3.25)),
            ("dbl", Json::obj(vec![("_hydra_double", Json::U64(7))])),
            (
                "ts",
                Json::obj(vec![("_hydra_unix_date", Json::U64(1_700_000_000))]),
            ),
            (
                "bin",
                Json::obj(vec![(
                    "_hydra_bytes_b64",
                    Json::str(base64(b"\x01\x02\xFF")),
                )]),
            ),
            ("str", Json::str("hello hydra")),
            ("arr", Json::Arr(vec![Json::U64(1), Json::str("two")])),
        ]);
        let encoded = encode_value(&doc);
        let decoded = decode_value(&encoded).expect("decode");
        assert_eq!(decoded.get("null_v"), &Json::Null);
        assert_eq!(decoded.get_bool("t"), Some(true));
        assert_eq!(decoded.get_bool("f"), Some(false));
        assert_eq!(decoded.get_u64("small"), Some(42));
        assert_eq!(decoded.get_u64("med"), Some(1000));
        assert_eq!(decoded.get_u64("big"), Some(100_000));
        assert_eq!(decoded.get_u64("huge"), Some(5_000_000_000));
        assert_eq!(decoded.get("neg").as_i64(), Some(-987_654));
        assert_eq!(decoded.get("flt").as_f64(), Some(3.25));
        assert_eq!(decoded.get("dbl").as_f64(), Some(7.0));
        assert_eq!(
            decoded.get("ts").get_u64("_hydra_unix_date"),
            Some(1_700_000_000)
        );
        assert_eq!(
            decoded.get("bin").get_str("_hydra_bytes_b64"),
            Some(base64(b"\x01\x02\xFF").as_str())
        );
        assert_eq!(decoded.get_str("str"), Some("hello hydra"));
        assert_eq!(decoded.get("arr").as_arr().len(), 2);
    }

    #[test]
    fn encodes_and_decodes_ws_push_and_handshake_token() {
        let msg = Json::obj(vec![("cmd", Json::str("matchmaking-complete"))]);
        let framed = encode_ws_push(&msg).expect("framed");
        assert_eq!(framed[0], 0x06);
        let len = u16::from_be_bytes([framed[1], framed[2]]) as usize;
        assert_eq!(len, framed.len() - 3);
        let decoded = decode_value(&framed).expect("decode framed");
        assert_eq!(decoded.get_str("cmd"), Some("matchmaking-complete"));

        let mut hs = vec![0u8; 0x15];
        let tok = b"pp-hydra-tok-123";
        hs[0x13..0x15].copy_from_slice(&(tok.len() as u16).to_be_bytes());
        hs.extend_from_slice(tok);
        assert_eq!(
            decode_ws_handshake_token(&hs).as_deref(),
            Some("pp-hydra-tok-123")
        );
        assert_eq!(decode_ws_handshake_token(&[0u8; 4]), None);
    }

    #[test]
    fn rejects_truncated_or_excessively_nested_payloads() {
        assert_eq!(decode_value(&[0x30, 0x10, b'a']), None);
        let deep = [0x50u8, 0x01].repeat(MAX_DEPTH + 4);
        assert_eq!(decode_value(&deep), None);
    }

    #[test]
    fn adversarial_decode_value_rejects_malformed_and_oversized_inputs() {
        // Empty payload yields empty object.
        assert_eq!(decode_value(&[]), Some(Json::obj(vec![])));
        // Unknown type tags.
        for bad_tag in [0x04u8, 0x05, 0x07, 0x72, 0xFF] {
            assert_eq!(decode_value(&[bad_tag]), None, "tag {bad_tag:#x}");
        }
        // Truncated scalar / header payloads.
        for trunc in [
            &[tag::WS_FRAME][..],
            &[tag::WS_FRAME, 0x00, 0x05, tag::TRUE][..],
            &[tag::INT8][..],
            &[tag::UINT8][..],
            &[tag::INT16, 0x01][..],
            &[tag::UINT16, 0x01][..],
            &[tag::INT32, 0x01, 0x02][..],
            &[tag::UINT32, 0x01, 0x02, 0x03][..],
            &[tag::INT64, 0x01, 0x02, 0x03, 0x04][..],
            &[tag::UINT64, 0x01][..],
            &[tag::BIGINT, 0x01][..],
            &[tag::FLOAT32, 0x3F, 0x80][..],
            &[tag::FLOAT64, 0x3F, 0xF0, 0x00][..],
            &[tag::DATE, 0x01, 0x02][..],
            &[tag::CHAR8][..],
            &[tag::CHAR16, 0x00][..],
            &[tag::CHAR32, 0x00, 0x00, 0x01][..],
            &[tag::BYTES8, 0x05, 0xAA, 0xBB][..],
            &[tag::BYTES16, 0x00, 0x10, 0xAA][..],
            &[tag::BYTES32, 0x00, 0x00, 0x00, 0x10, 0xAA][..],
            &[tag::ARRAY8, 0x02, tag::TRUE][..],
            &[tag::ARRAY16, 0x00, 0x02, tag::TRUE][..],
            &[tag::ARRAY32, 0x00, 0x00, 0x00, 0x02, tag::TRUE][..],
            &[
                tag::ARRAY64,
                0x00,
                0x00,
                0x00,
                0x00,
                0x00,
                0x00,
                0x00,
                0x02,
                tag::TRUE,
            ][..],
            &[tag::MAP8, 0x01, tag::CHAR8, 0x01, b'k'][..],
            &[tag::COMPRESSED][..],
            &[tag::COMPRESSED, 0x01, tag::TRUE][..], // unsupported compression fmt
            &[tag::LOCALIZATION, tag::TRUE, tag::TRUE][..],
            &[tag::CALENDAR, tag::TRUE][..],
            &[tag::FILE_REFERENCE, tag::TRUE, tag::TRUE][..],
            &[tag::STORE_ENABLED, tag::TRUE][..],
        ] {
            assert_eq!(decode_value(trunc), None, "trunc {trunc:?}");
        }
        // Oversized lengths / counts (no OOM or integer overflow).
        let huge_str = [tag::CHAR32, 0xFF, 0xFF, 0xFF, 0xFF];
        assert_eq!(decode_value(&huge_str), None);
        let huge_bin = [tag::BYTES32, 0x7F, 0xFF, 0xFF, 0xFF];
        assert_eq!(decode_value(&huge_bin), None);
        let huge_arr64 = [tag::ARRAY64, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF];
        assert_eq!(decode_value(&huge_arr64), None);
        let huge_map64 = [tag::MAP64, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF];
        assert_eq!(decode_value(&huge_map64), None);
        let over_col = [tag::ARRAY32, 0x00, 0x01, 0x00, 0x01]; // MAX_COLLECTION + 1
        assert_eq!(decode_value(&over_col), None);
        // Malformed UTF-8 in CHAR8 is lossy-decoded without panicking.
        let bad_utf8 = [tag::CHAR8, 0x03, 0xFF, 0xFE, 0xFD];
        assert!(matches!(decode_value(&bad_utf8), Some(Json::Str(_))));
        // Non-finite FLOAT32/FLOAT64 normalize to Null.
        let mut nan32 = vec![tag::FLOAT32];
        nan32.extend_from_slice(&f32::NAN.to_be_bytes());
        assert_eq!(decode_value(&nan32), Some(Json::Null));
        let mut inf64 = vec![tag::FLOAT64];
        inf64.extend_from_slice(&f64::NEG_INFINITY.to_be_bytes());
        assert_eq!(decode_value(&inf64), Some(Json::Null));
        // WS handshake token rejects zero-len, oversized (>4096), truncated, and invalid UTF-8.
        let mut hs_zero = vec![0u8; 0x15];
        hs_zero[0x13..0x15].copy_from_slice(&0u16.to_be_bytes());
        assert_eq!(decode_ws_handshake_token(&hs_zero), None);
        let mut hs_big = vec![0u8; 0x15];
        hs_big[0x13..0x15].copy_from_slice(&5000u16.to_be_bytes());
        assert_eq!(decode_ws_handshake_token(&hs_big), None);
        let mut hs_trunc = vec![0u8; 0x18];
        hs_trunc[0x13..0x15].copy_from_slice(&10u16.to_be_bytes());
        assert_eq!(decode_ws_handshake_token(&hs_trunc), None);
        let mut hs_bad_utf8 = vec![0u8; 0x15];
        hs_bad_utf8[0x13..0x15].copy_from_slice(&2u16.to_be_bytes());
        hs_bad_utf8.extend_from_slice(&[0xFF, 0xFE]);
        assert_eq!(decode_ws_handshake_token(&hs_bad_utf8), None);
        // Oversized WS push returns None instead of truncating u16 length.
        let big_push = Json::str("x".repeat(70_000));
        assert_eq!(encode_ws_push(&big_push), None);
    }
}
