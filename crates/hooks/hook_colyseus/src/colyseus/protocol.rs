//! Colyseus binary WebSocket wire protocol codes, frame helpers, and
//! commerce/admin path refusal.
//!
//! Matches Colyseus 0.14–0.16 `Protocol` constants:
//! - `JOIN_ROOM` (10): `[10][u8 len][reconnection_token][u8 len][serializer_id]`
//! - `ERROR` (11): `[11][msgpack error_code][msgpack message]`
//! - `LEAVE_ROOM` (12): `[12]`
//! - `ROOM_DATA` (13): `[13][msgpack type][msgpack payload?]`
//! - `ROOM_STATE` (14): `[14][raw bytes]`
//! - `ROOM_STATE_PATCH` (15): `[15][raw bytes]`
//! - `ROOM_DATA_SCHEMA` (16): `[16][raw bytes]`
//! - `ROOM_DATA_BYTES` (17): `[17][msgpack type][raw bytes]`

use crate::util::json::Json;

/// Colyseus protocol code for joining or acknowledging a room seat.
pub const JOIN_ROOM: u8 = 10;
/// Colyseus protocol code for server error frames.
pub const ERROR: u8 = 11;
/// Colyseus protocol code for leaving a room.
pub const LEAVE_ROOM: u8 = 12;
/// Colyseus protocol code for MessagePack room messages.
pub const ROOM_DATA: u8 = 13;
/// Colyseus protocol code for full serialized room state snapshots.
pub const ROOM_STATE: u8 = 14;
/// Colyseus protocol code for incremental room state patches.
pub const ROOM_STATE_PATCH: u8 = 15;
/// Colyseus protocol code for schema-encoded room data.
pub const ROOM_DATA_SCHEMA: u8 = 16;
/// Colyseus protocol code for raw binary room data messages.
pub const ROOM_DATA_BYTES: u8 = 17;

/// Standard Colyseus error code for refused/unauthorized operations.
pub const ERR_MATCHMAKE_UNAUTHORIZED: i32 = 4215;

/// Path segments belonging to billing, store, purchase, currency, wallet,
/// entitlement, or admin APIs that must be refused in local play (`LEGAL.md`).
const REFUSED_SEGMENTS: &[&str] = &[
    "admin",
    "billing",
    "catalog",
    "checkout",
    "commerce",
    "currency",
    "currencies",
    "entitlement",
    "iap",
    "invoice",
    "order",
    "payment",
    "purchase",
    "receipt",
    "redeem",
    "store",
    "subscription",
    "wallet",
];

fn from_hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode_inner(s: &str, plus_as_space: bool) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) =
                (from_hex_digit(bytes[i + 1]), from_hex_digit(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        if plus_as_space && bytes[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Percent-decodes a URL query component safely (`+` becomes space, lossy UTF-8).
pub fn percent_decode(s: &str) -> String {
    percent_decode_inner(s, true)
}

/// Percent-decodes a URL path component safely (preserves literal `+`, lossy UTF-8).
pub fn percent_decode_path(s: &str) -> String {
    percent_decode_inner(s, false)
}

/// Largest UTF-8 character boundary `<= max_bytes` within `s`.
fn floor_utf8_boundary(s: &str, max_bytes: usize) -> usize {
    let mut len = s.len().min(max_bytes);
    while len > 0 && !s.is_char_boundary(len) {
        len -= 1;
    }
    len
}

/// Whether `path` targets a store, billing, purchase, entitlement, or admin route
/// that must be refused with `403`.
pub fn is_refused_path(raw_path: &str) -> bool {
    let clean = raw_path.split('?').next().unwrap_or(raw_path);
    let mut decoded = clean.to_string();
    for _ in 0..3 {
        let next = percent_decode_path(&decoded);
        if next == decoded {
            break;
        }
        decoded = next;
    }
    let normalized = decoded
        .replace('\0', "")
        .replace('\\', "/")
        .to_ascii_lowercase();
    normalized
        .split('/')
        .filter(|seg| !seg.is_empty())
        .any(|seg| {
            REFUSED_SEGMENTS
                .iter()
                .any(|prefix| seg.starts_with(prefix))
        })
}

/// Builds a Colyseus JSON error payload (`{"code": ..., "error": ...}`).
pub fn error_json(code: i32, message: &str) -> String {
    Json::obj(vec![
        ("code", Json::int(code as i64)),
        ("error", Json::str(message)),
    ])
    .to_string()
}

/// Encodes a Colyseus `JOIN_ROOM` server frame:
/// `[JOIN_ROOM][u8 len][reconnection_token][u8 len][serializer_id]`.
pub fn encode_join_room(reconnection_token: &str, serializer_id: &str) -> Vec<u8> {
    let tok_len = floor_utf8_boundary(reconnection_token, 255);
    let ser_len = floor_utf8_boundary(serializer_id, 255);
    let mut out = Vec::with_capacity(3 + tok_len + ser_len);
    out.push(JOIN_ROOM);
    out.push(tok_len as u8);
    out.extend_from_slice(&reconnection_token.as_bytes()[..tok_len]);
    out.push(ser_len as u8);
    out.extend_from_slice(&serializer_id.as_bytes()[..ser_len]);
    out
}

/// Decodes a Colyseus `JOIN_ROOM` server frame into `(reconnection_token, serializer_id)`.
pub fn decode_join_room(frame: &[u8]) -> Option<(String, String)> {
    if frame.len() < 3 || frame[0] != JOIN_ROOM {
        return None;
    }
    let tok_len = frame[1] as usize;
    let tok_end = 2usize.checked_add(tok_len)?;
    if frame.len() <= tok_end {
        return None;
    }
    let tok = std::str::from_utf8(&frame[2..tok_end]).ok()?.to_string();
    let ser_len = frame[tok_end] as usize;
    let ser_start = tok_end.checked_add(1)?;
    let ser_end = ser_start.checked_add(ser_len)?;
    if frame.len() < ser_end {
        return None;
    }
    let ser = std::str::from_utf8(&frame[ser_start..ser_end])
        .ok()?
        .to_string();
    Some((tok, ser))
}

/// Encodes a Colyseus `ERROR` frame using compact MessagePack integer + string fields.
pub fn encode_error(code: i32, message: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(16 + message.len());
    out.push(ERROR);
    encode_msgpack_i32(&mut out, code);
    encode_msgpack_str(&mut out, message);
    out
}

/// Encodes a Colyseus `LEAVE_ROOM` frame (`[12]`).
pub fn encode_leave_room() -> Vec<u8> {
    vec![LEAVE_ROOM]
}

fn encode_msgpack_i32(out: &mut Vec<u8>, v: i32) {
    if (0..=127).contains(&v) {
        out.push(v as u8);
    } else if (-32..0).contains(&v) {
        out.push(v as i8 as u8);
    } else if (0..=0xFF).contains(&v) {
        out.push(0xCC);
        out.push(v as u8);
    } else if (0..=0xFFFF).contains(&v) {
        out.push(0xCD);
        out.extend_from_slice(&(v as u16).to_be_bytes());
    } else {
        out.push(0xD2);
        out.extend_from_slice(&v.to_be_bytes());
    }
}

fn encode_msgpack_str(out: &mut Vec<u8>, s: &str) {
    let b = s.as_bytes();
    if b.len() <= 31 {
        out.push(0xA0 | b.len() as u8);
    } else if b.len() <= 0xFF {
        out.push(0xD9);
        out.push(b.len() as u8);
    } else if b.len() <= 0xFFFF {
        out.push(0xDA);
        out.extend_from_slice(&(b.len() as u16).to_be_bytes());
    } else {
        let len = b.len().min(u32::MAX as usize);
        out.push(0xDB);
        out.extend_from_slice(&(len as u32).to_be_bytes());
        out.extend_from_slice(&b[..len]);
        return;
    }
    out.extend_from_slice(b);
}

/// Classifies an incoming binary frame from a Colyseus client.
#[derive(Debug, PartialEq, Eq)]
pub enum ClientFrame<'a> {
    /// Client acknowledgement of a `JOIN_ROOM` frame.
    JoinAck,
    /// Client request to leave the room.
    LeaveRoom,
    /// Raw MessagePack room data frame.
    RoomData(&'a [u8]),
    /// Raw binary room data frame.
    RoomDataBytes(&'a [u8]),
    /// Full serialized room state snapshot frame.
    RoomState(&'a [u8]),
    /// Incremental room state patch frame.
    RoomStatePatch(&'a [u8]),
    /// Schema-encoded room data frame.
    RoomDataSchema(&'a [u8]),
    /// Unrecognized protocol code byte.
    Unknown(u8),
}

/// Parses a Colyseus binary frame header safely without allocating.
pub fn parse_client_frame(data: &[u8]) -> Option<ClientFrame<'_>> {
    let &code = data.first()?;
    Some(match code {
        JOIN_ROOM => ClientFrame::JoinAck,
        LEAVE_ROOM => ClientFrame::LeaveRoom,
        ROOM_DATA => ClientFrame::RoomData(data),
        ROOM_DATA_BYTES => ClientFrame::RoomDataBytes(data),
        ROOM_STATE => ClientFrame::RoomState(data),
        ROOM_STATE_PATCH => ClientFrame::RoomStatePatch(data),
        ROOM_DATA_SCHEMA => ClientFrame::RoomDataSchema(data),
        other => ClientFrame::Unknown(other),
    })
}

/// Encodes a LAN relay envelope carrying `(room_id, raw_colyseus_frame)`.
/// Format: `[u16 LE room_id_len][room_id UTF-8][raw_colyseus_frame]`.
pub fn encode_lan_relay(room_id: &str, frame: &[u8]) -> Vec<u8> {
    let rid_len = floor_utf8_boundary(room_id, u16::MAX as usize);
    let mut out = Vec::with_capacity(2 + rid_len + frame.len());
    out.extend_from_slice(&(rid_len as u16).to_le_bytes());
    out.extend_from_slice(&room_id.as_bytes()[..rid_len]);
    out.extend_from_slice(frame);
    out
}

/// Decodes a LAN relay envelope into `(room_id, raw_colyseus_frame)`.
pub fn decode_lan_relay(data: &[u8]) -> Option<(&str, &[u8])> {
    if data.len() < 3 {
        return None;
    }
    let rid_len = u16::from_le_bytes([data[0], data[1]]) as usize;
    let end = 2usize.checked_add(rid_len)?;
    if data.len() <= end || rid_len == 0 {
        return None;
    }
    let room_id = std::str::from_utf8(&data[2..end]).ok()?;
    Some((room_id, &data[end..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_room_and_relay_roundtrip() {
        let frame = encode_join_room("tok-abc-123", "none");
        let (tok, ser) = decode_join_room(&frame).expect("decoded join");
        assert_eq!(tok, "tok-abc-123");
        assert_eq!(ser, "none");

        let data_frame = [ROOM_DATA, 0xA4, b'p', b'i', b'n', b'g', 0x01];
        let relayed = encode_lan_relay("room-42", &data_frame);
        let (rid, payload) = decode_lan_relay(&relayed).expect("decoded relay");
        assert_eq!(rid, "room-42");
        assert_eq!(payload, &data_frame);
    }

    #[test]
    fn utf8_truncation_preserves_valid_char_boundaries() {
        // 100 3-byte chars = 300 bytes (> 255); must truncate cleanly on a char boundary.
        let long_utf8 = "★".repeat(100);
        let join = encode_join_room(&long_utf8, &long_utf8);
        let (tok, ser) = decode_join_room(&join).expect("valid utf8 after truncation");
        assert!(tok.len() <= 255);
        assert_eq!(tok.len() % 3, 0);
        assert_eq!(ser, tok);

        let relay = encode_lan_relay(&long_utf8, &[ROOM_DATA, 0x01]);
        let (rid, payload) = decode_lan_relay(&relay).expect("valid utf8 relay");
        assert_eq!(rid, long_utf8);
        assert_eq!(payload, &[ROOM_DATA, 0x01]);
    }

    #[test]
    fn error_frame_and_client_classification() {
        let err = encode_error(4000, "room full");
        assert_eq!(err[0], ERROR);
        assert!(err.ends_with(b"room full"));

        assert_eq!(parse_client_frame(&[JOIN_ROOM]), Some(ClientFrame::JoinAck));
        assert_eq!(
            parse_client_frame(&[LEAVE_ROOM]),
            Some(ClientFrame::LeaveRoom)
        );
        assert_eq!(
            parse_client_frame(&[ROOM_DATA, 1, 2]),
            Some(ClientFrame::RoomData(&[ROOM_DATA, 1, 2]))
        );
        assert_eq!(
            parse_client_frame(&[ROOM_DATA_BYTES, 1, 2]),
            Some(ClientFrame::RoomDataBytes(&[ROOM_DATA_BYTES, 1, 2]))
        );
        assert_eq!(parse_client_frame(&[]), None);
    }

    #[test]
    fn refuses_commerce_and_admin_paths() {
        for p in [
            "/admin/users",
            "admin/users",
            r"\admin\users",
            "/ad%00min/users",
            "/billing/checkout",
            "/store/items",
            "store/items",
            "/%73tore/items",
            "/%2573tore/items",
            "/api/purchases",
            "/wallet/balance",
            "/entitlements",
            "/commerce/offers",
            "/invoices/1",
        ] {
            assert!(is_refused_path(p), "expected refused for {p}");
        }
        assert!(!is_refused_path("/matchmake/joinOrCreate/battle"));
        assert!(!is_refused_path("/local/room123"));
        assert_eq!(percent_decode_path("room+1%20test"), "room+1 test");
        assert_eq!(percent_decode("room+1%20test"), "room 1 test");
    }
}
