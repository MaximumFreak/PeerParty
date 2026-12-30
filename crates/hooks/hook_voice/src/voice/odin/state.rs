//! Shared LAN protocol, token/auth parsing, proximity helpers, audio resampling, and
//! token generation for ODIN Voice (v1.x and v2.x) stand-ins.

use std::collections::VecDeque;

use peerparty_core::PeerId;
use peerparty_hook_rt::util::{crypto, encoding, json};

pub const ROOM_PREFIX: &str = "odin:";
pub const DEFAULT_CUSTOMER: &str = "peerparty";
pub const MAX_USER_DATA: usize = 64 * 1024;
pub const MAX_MSG_LEN: usize = 256 * 1024;
pub const MAX_DATAGRAM_LEN: usize = 64 * 1024;
pub const MAX_RING_SAMPLES: usize = 48_000 * 2; // 1 s @ 48 kHz stereo

/// Wire tags carried inside `voice::send_data` / `voice::send_data_to` frames for an
/// `odin:<room_id>` voice room.
pub mod wire {
    pub const HELLO: u8 = 0x01;
    pub const PEER_USER_DATA: u8 = 0x02;
    pub const ROOM_USER_DATA: u8 = 0x03;
    pub const POSITION: u8 = 0x04;
    pub const MESSAGE: u8 = 0x05;
    pub const V2_DATAGRAM: u8 = 0x06;
    pub const V2_SOCKET_DATA: u8 = 0x07;
    pub const V2_SOCKET_RESET: u8 = 0x08;
    pub const V2_RPC: u8 = 0x09;
}

/// Decoded room identity extracted from an ODIN JWT or v2 authentication JSON string.
#[derive(Clone, Debug, PartialEq)]
pub struct ParsedAuth {
    pub room_id: String,
    pub user_id: String,
    pub customer: String,
    pub initial_user_data: Option<Vec<u8>>,
    pub initial_position: Option<[f32; 3]>,
}

/// Deterministic, non-zero 32-bit peer identifier derived from PeerParty's 16-byte `PeerId`.
pub fn peer_id_u32(peer: PeerId) -> u32 {
    crate::voice::fnv1a_u32(peer.0)
}

/// Deterministic, non-zero 64-bit peer identifier (widening `peer_id_u32`).
pub fn peer_id_u64(peer: PeerId) -> u64 {
    u64::from(peer_id_u32(peer))
}

/// LAN voice room name for an ODIN room id.
pub fn voice_room_name(room_id: &str) -> String {
    format!("{ROOM_PREFIX}{room_id}")
}

/// Parse an ODIN v1 JWT or v2 authentication string (either a raw JWT or a JSON object
/// containing `token` and optional `user_data` / `position`).
pub fn parse_auth(raw: &str, fallback_user_id: &str) -> ParsedAuth {
    let trimmed = raw.trim();
    let mut owned_token: Option<String> = None;
    let mut initial_user_data = None;
    let mut initial_position = None;
    let mut direct_room = None;
    let mut direct_user = None;
    let mut direct_customer = None;

    if trimmed.starts_with('{')
        && let Some(val) = json::Json::parse(trimmed)
    {
        if let Some(t) = val.get("token").as_str() {
            owned_token = Some(t.to_string());
        }
        if let Some(r) = extract_room_id(&val) {
            direct_room = Some(r);
        }
        if let Some(u) = val
            .get("user_id")
            .as_str()
            .or_else(|| val.get("uid").as_str())
            .filter(|s| !s.is_empty())
        {
            direct_user = Some(u.to_string());
        }
        if let Some(c) = val
            .get("customer")
            .as_str()
            .or_else(|| val.get("cid").as_str())
            .filter(|s| !s.is_empty())
        {
            direct_customer = Some(c.to_string());
        }
        initial_user_data = parse_user_data_json(val.get("user_data"));
        initial_position = parse_position_json(val.get("position"));
    }

    let mut room_id = direct_room;
    let mut user_id = direct_user;
    let mut customer = direct_customer;

    let token_str = owned_token.as_deref().unwrap_or(trimmed);
    if let Some(payload) = decode_jwt_payload(token_str) {
        if room_id.is_none() {
            room_id = extract_room_id(&payload);
        }
        if user_id.is_none() {
            user_id = payload
                .get("uid")
                .as_str()
                .or_else(|| payload.get("sub").as_str())
                .filter(|s| !s.is_empty())
                .map(String::from);
        }
        if customer.is_none() {
            customer = payload
                .get("cid")
                .as_str()
                .filter(|s| !s.is_empty())
                .map(String::from);
        }
    }

    let room_id = room_id.unwrap_or_else(|| {
        if !trimmed.is_empty() && !trimmed.starts_with('{') && !trimmed.contains('.') {
            trimmed.chars().take(128).collect()
        } else {
            let digest = crypto::sha256(trimmed.as_bytes());
            format!("room-{}", encoding::hex(&digest[..6]))
        }
    });
    let user_id = user_id.unwrap_or_else(|| {
        if fallback_user_id.is_empty() {
            "player".to_string()
        } else {
            fallback_user_id.to_string()
        }
    });
    let customer = customer.unwrap_or_else(|| DEFAULT_CUSTOMER.to_string());

    ParsedAuth {
        room_id,
        user_id,
        customer,
        initial_user_data,
        initial_position,
    }
}

fn decode_jwt_payload(token: &str) -> Option<json::Json> {
    let mut parts = token.split('.');
    let _header = parts.next()?;
    let payload_b64 = parts.next()?;
    let bytes = encoding::base64_decode(payload_b64)?;
    let text = std::str::from_utf8(&bytes).ok()?;
    json::Json::parse(text)
}

fn extract_room_id(v: &json::Json) -> Option<String> {
    for key in ["rid", "room_id", "room"] {
        let field = v.get(key);
        if let Some(s) = field.as_str().filter(|s| !s.is_empty()) {
            return Some(s.to_string());
        }
        let arr = field.as_arr();
        if let Some(first) = arr
            .iter()
            .find_map(|item| item.as_str().filter(|s| !s.is_empty()))
        {
            return Some(first.to_string());
        }
    }
    None
}

pub fn parse_user_data_json(v: &json::Json) -> Option<Vec<u8>> {
    match v {
        json::Json::Str(s) => {
            if let Some(decoded) = encoding::base64_decode(s)
                && decoded.len() <= MAX_USER_DATA
            {
                Some(decoded)
            } else {
                Some(s.as_bytes().iter().copied().take(MAX_USER_DATA).collect())
            }
        }
        json::Json::Arr(items) => {
            let mut out = Vec::with_capacity(items.len().min(MAX_USER_DATA));
            for item in items.iter().take(MAX_USER_DATA) {
                let n = item.as_u64()?;
                out.push((n & 0xff) as u8);
            }
            Some(out)
        }
        _ => None,
    }
}

fn parse_position_json(v: &json::Json) -> Option<[f32; 3]> {
    match v {
        json::Json::Arr(items) if items.len() >= 2 => {
            let x = items.first().and_then(json::Json::as_f64)? as f32;
            let y = items.get(1).and_then(json::Json::as_f64)? as f32;
            let z = items.get(2).and_then(json::Json::as_f64).unwrap_or(0.0) as f32;
            if x.is_finite() && y.is_finite() && z.is_finite() {
                Some([x, y, z])
            } else {
                None
            }
        }
        json::Json::Obj(_) => {
            let x = v.get("x").as_f64()? as f32;
            let y = v.get("y").as_f64()? as f32;
            let z = v.get("z").as_f64().unwrap_or(0.0) as f32;
            if x.is_finite() && y.is_finite() && z.is_finite() {
                Some([x, y, z])
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Encode a `HELLO` packet: peer_id(4) | uid_len(2) | uid | ud_len(4) | ud | pos(12) | has_pos(1).
pub fn encode_hello(
    peer_id: u32,
    user_id: &str,
    user_data: &[u8],
    pos: Option<[f32; 3]>,
) -> Vec<u8> {
    let uid = user_id.as_bytes();
    let uid_len = uid.len().min(1024);
    let ud_len = user_data.len().min(MAX_USER_DATA);
    let mut out = Vec::with_capacity(1 + 4 + 2 + uid_len + 4 + ud_len + 13);
    out.push(wire::HELLO);
    out.extend_from_slice(&peer_id.to_le_bytes());
    out.extend_from_slice(&(uid_len as u16).to_le_bytes());
    out.extend_from_slice(uid.get(..uid_len).unwrap_or(uid));
    out.extend_from_slice(&(ud_len as u32).to_le_bytes());
    out.extend_from_slice(user_data.get(..ud_len).unwrap_or(user_data));
    for c in pos.unwrap_or([0.0, 0.0, 0.0]) {
        out.extend_from_slice(&c.to_le_bytes());
    }
    out.push(u8::from(pos.is_some()));
    out
}

#[derive(Clone, Debug, PartialEq)]
pub struct HelloMsg {
    pub peer_id: u32,
    pub user_id: String,
    pub user_data: Vec<u8>,
    pub pos: Option<[f32; 3]>,
}

pub fn decode_hello(data: &[u8]) -> Option<HelloMsg> {
    let (&tag, rest) = data.split_first()?;
    if tag != wire::HELLO {
        return None;
    }
    let (&[p0, p1, p2, p3, u0, u1], rest) = rest.split_first_chunk::<6>()?;
    let peer_id = u32::from_le_bytes([p0, p1, p2, p3]);
    let uid_len = u16::from_le_bytes([u0, u1]) as usize;
    let (uid_bytes, rest) = rest.split_at_checked(uid_len)?;
    let (&[d0, d1, d2, d3], rest) = rest.split_first_chunk::<4>()?;
    let user_id = String::from_utf8_lossy(uid_bytes).into_owned();
    let ud_len = u32::from_le_bytes([d0, d1, d2, d3]) as usize;
    if ud_len > MAX_USER_DATA {
        return None;
    }
    let (ud_bytes, rest) = rest.split_at_checked(ud_len)?;
    let (&[x0, x1, x2, x3, y0, y1, y2, y3, z0, z1, z2, z3], tail) =
        rest.split_first_chunk::<12>()?;
    let user_data = ud_bytes.to_vec();
    let x = f32::from_le_bytes([x0, x1, x2, x3]);
    let y = f32::from_le_bytes([y0, y1, y2, y3]);
    let z = f32::from_le_bytes([z0, z1, z2, z3]);
    let has_pos = match tail.first().copied() {
        Some(flag) => flag != 0,
        None => x != 0.0 || y != 0.0 || z != 0.0,
    };
    let pos = if has_pos && x.is_finite() && y.is_finite() && z.is_finite() {
        Some([x, y, z])
    } else {
        None
    };
    Some(HelloMsg {
        peer_id: peer_id.max(1),
        user_id,
        user_data,
        pos,
    })
}

pub fn encode_tagged(tag: u8, payload: &[u8], limit: usize) -> Vec<u8> {
    let len = payload.len().min(limit);
    let mut out = Vec::with_capacity(1 + len);
    out.push(tag);
    out.extend_from_slice(payload.get(..len).unwrap_or(payload));
    out
}

pub fn encode_position(pos: [f32; 3]) -> Vec<u8> {
    let mut out = Vec::with_capacity(13);
    out.push(wire::POSITION);
    for c in pos {
        out.extend_from_slice(&c.to_le_bytes());
    }
    out
}

pub fn decode_position(data: &[u8]) -> Option<[f32; 3]> {
    let (&tag, rest) = data.split_first()?;
    if tag != wire::POSITION {
        return None;
    }
    let (&[x0, x1, x2, x3, y0, y1, y2, y3, z0, z1, z2, z3], _) = rest.split_first_chunk::<12>()?;
    let x = f32::from_le_bytes([x0, x1, x2, x3]);
    let y = f32::from_le_bytes([y0, y1, y2, y3]);
    let z = f32::from_le_bytes([z0, z1, z2, z3]);
    if x.is_finite() && y.is_finite() && z.is_finite() {
        Some([x, y, z])
    } else {
        None
    }
}

pub fn encode_v2_datagram(channel_mask: u64, ssrc_id: u32, payload: &[u8]) -> Vec<u8> {
    let len = payload.len().min(MAX_DATAGRAM_LEN);
    let mut out = Vec::with_capacity(1 + 8 + 4 + len);
    out.push(wire::V2_DATAGRAM);
    out.extend_from_slice(&channel_mask.to_le_bytes());
    out.extend_from_slice(&ssrc_id.to_le_bytes());
    out.extend_from_slice(payload.get(..len).unwrap_or(payload));
    out
}

pub fn decode_v2_datagram(data: &[u8]) -> Option<(u64, u32, &[u8])> {
    let (&tag, rest) = data.split_first()?;
    if tag != wire::V2_DATAGRAM {
        return None;
    }
    let (&[c0, c1, c2, c3, c4, c5, c6, c7, s0, s1, s2, s3], payload) =
        rest.split_first_chunk::<12>()?;
    let channel_mask = u64::from_le_bytes([c0, c1, c2, c3, c4, c5, c6, c7]);
    let ssrc_id = u32::from_le_bytes([s0, s1, s2, s3]);
    if payload.len() > MAX_DATAGRAM_LEN {
        return None;
    }
    Some((channel_mask, ssrc_id, payload))
}

pub fn encode_v2_socket_data(kind: u8, label: i32, priority: i32, payload: &[u8]) -> Vec<u8> {
    let len = payload.len().min(MAX_MSG_LEN);
    let mut out = Vec::with_capacity(1 + 1 + 4 + 4 + len);
    out.push(wire::V2_SOCKET_DATA);
    out.push(kind);
    out.extend_from_slice(&label.to_le_bytes());
    out.extend_from_slice(&priority.to_le_bytes());
    out.extend_from_slice(payload.get(..len).unwrap_or(payload));
    out
}

pub fn decode_v2_socket_data(data: &[u8]) -> Option<(u8, i32, i32, &[u8])> {
    let (&tag, rest) = data.split_first()?;
    if tag != wire::V2_SOCKET_DATA {
        return None;
    }
    let (&[kind, l0, l1, l2, l3, p0, p1, p2, p3], payload) = rest.split_first_chunk::<9>()?;
    let label = i32::from_le_bytes([l0, l1, l2, l3]);
    let priority = i32::from_le_bytes([p0, p1, p2, p3]);
    if payload.len() > MAX_MSG_LEN {
        return None;
    }
    Some((kind, label, priority, payload))
}

pub fn encode_v2_socket_reset(label: i32) -> Vec<u8> {
    let mut out = Vec::with_capacity(5);
    out.push(wire::V2_SOCKET_RESET);
    out.extend_from_slice(&label.to_le_bytes());
    out
}

pub fn decode_v2_socket_reset(data: &[u8]) -> Option<i32> {
    let (&tag, rest) = data.split_first()?;
    if tag != wire::V2_SOCKET_RESET {
        return None;
    }
    let (&label_bytes, _) = rest.split_first_chunk::<4>()?;
    Some(i32::from_le_bytes(label_bytes))
}

/// ODIN v1 unit-circle proximity check: peers within scaled radius 1.0 can hear each other.
/// If either peer has not set a position (both default to `None`), proximity culling is inactive.
pub fn in_proximity_2d(local: Option<[f32; 2]>, remote: Option<[f32; 2]>, scale: f32) -> bool {
    let (Some([lx, ly]), Some([rx, ry])) = (local, remote) else {
        return true;
    };
    if !scale.is_finite() || scale <= 0.0 {
        return true;
    }
    let dx = (lx - rx) * scale;
    let dy = (ly - ry) * scale;
    dx.hypot(dy) <= 1.0
}

/// Convert interleaved `f32` (`[-1.0, 1.0]`) samples to `i16`.
pub fn f32_to_i16(samples: &[f32]) -> Vec<i16> {
    samples
        .iter()
        .map(|&s| {
            let clamped = if s.is_finite() {
                s.clamp(-1.0, 1.0)
            } else {
                0.0
            };
            (clamped * 32767.0).round() as i16
        })
        .collect()
}

/// Convert interleaved `i16` samples to `f32` (`[-1.0, 1.0]`).
pub fn i16_to_f32(samples: &[i16]) -> Vec<f32> {
    samples.iter().map(|&s| f32::from(s) / 32768.0).collect()
}

/// Convert interleaved `f32` audio between mono/stereo channel counts and sample rates.
pub fn convert_interleaved_f32(
    input: &[f32],
    from_rate: u32,
    from_ch: usize,
    to_rate: u32,
    to_ch: usize,
) -> Vec<f32> {
    if input.is_empty() || from_rate == 0 || to_rate == 0 || from_ch == 0 || to_ch == 0 {
        return Vec::new();
    }
    let in_frames = input.len() / from_ch;
    if in_frames == 0 {
        return Vec::new();
    }

    let ch_adapted: std::borrow::Cow<'_, [f32]> = if from_ch == to_ch {
        std::borrow::Cow::Borrowed(input.get(..in_frames * from_ch).unwrap_or(input))
    } else if from_ch == 1 && to_ch == 2 {
        let mut out = Vec::with_capacity(in_frames * 2);
        for &s in input.iter().take(in_frames) {
            out.push(s);
            out.push(s);
        }
        std::borrow::Cow::Owned(out)
    } else if from_ch == 2 && to_ch == 1 {
        let mut out = Vec::with_capacity(in_frames);
        let slice = input.get(..in_frames * 2).unwrap_or(input);
        for frame in slice.as_chunks::<2>().0 {
            out.push(0.5 * (frame[0] + frame[1]));
        }
        std::borrow::Cow::Owned(out)
    } else {
        let mut out = Vec::with_capacity(in_frames * to_ch);
        let slice = input.get(..in_frames * from_ch).unwrap_or(input);
        for frame in slice.chunks_exact(from_ch) {
            for c in 0..to_ch {
                out.push(frame.get(c % from_ch).copied().unwrap_or(0.0));
            }
        }
        std::borrow::Cow::Owned(out)
    };

    if from_rate == to_rate {
        return ch_adapted.into_owned();
    }

    let out_frames = ((in_frames as u64 * to_rate as u64) / from_rate as u64).max(1) as usize;
    let out_frames = out_frames.min(MAX_RING_SAMPLES / to_ch.max(1));
    let mut out = Vec::with_capacity(out_frames * to_ch);
    let step = from_rate as f64 / to_rate as f64;
    for i in 0..out_frames {
        let pos = i as f64 * step;
        let idx = (pos as usize).min(in_frames - 1);
        let next = (idx + 1).min(in_frames - 1);
        let frac = (pos - idx as f64) as f32;
        for c in 0..to_ch {
            let a = ch_adapted.get(idx * to_ch + c).copied().unwrap_or(0.0);
            let b = ch_adapted.get(next * to_ch + c).copied().unwrap_or(0.0);
            out.push(a + (b - a) * frac);
        }
    }
    out
}

/// RMS power in dBFS (`-120.0` for digital silence).
pub fn rms_dbfs(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return -120.0;
    }
    let mut sum = 0.0f64;
    for &s in samples {
        if s.is_finite() {
            let v = f64::from(s);
            sum += v * v;
        }
    }
    let rms = (sum / samples.len() as f64).sqrt();
    if rms <= 1e-6 {
        -120.0
    } else {
        (20.0 * rms.log10()) as f32
    }
}

/// Push interleaved float samples into a bounded ring buffer, dropping oldest samples if full.
pub fn push_ring(ring: &mut VecDeque<f32>, samples: &[f32], max_samples: usize) {
    let cap = max_samples.max(1);
    if samples.len() >= cap {
        ring.clear();
        ring.extend(samples.get(samples.len() - cap..).unwrap_or(samples));
        return;
    }
    let overflow = (ring.len() + samples.len()).saturating_sub(cap);
    if overflow > 0 {
        ring.drain(..overflow);
    }
    ring.extend(samples);
}

/// Drain up to `out.len()` float samples from a ring buffer, zero-padding any remainder.
pub fn read_ring_into(ring: &mut VecDeque<f32>, out: &mut [f32]) -> usize {
    let n = ring.len().min(out.len());
    if n > 0 {
        let (s1, s2) = ring.as_slices();
        let c1 = s1.len().min(n);
        if let (Some(dst1), Some(src1)) = (out.get_mut(..c1), s1.get(..c1)) {
            dst1.copy_from_slice(src1);
        }
        let c2 = n - c1;
        if c2 > 0
            && let (Some(dst2), Some(src2)) = (out.get_mut(c1..n), s2.get(..c2))
        {
            dst2.copy_from_slice(src2);
        }
        ring.drain(..n);
    }
    if let Some(rest) = out.get_mut(n..) {
        rest.fill(0.0);
    }
    n
}

/// Generate a local 44-character Base64 access key (32 bytes -> 44 Base64 chars) matching
/// ODIN's access key format for local LAN token generation.
pub fn generate_access_key() -> String {
    let mut bytes = [0u8; 32];
    bytes[0] = 0x01;
    let rnd = crypto::random_bytes(31);
    if let (Some(dst), Some(src)) = (bytes.get_mut(1..), rnd.get(..31)) {
        dst.copy_from_slice(src);
    }
    encoding::base64(&bytes)
}

/// Derive a deterministic key ID string from an access key.
pub fn access_key_id(access_key: &str) -> String {
    let digest = crypto::sha256(access_key.as_bytes());
    encoding::base64url(digest.get(..9).unwrap_or(&digest))
}

/// Derive a deterministic Base64 public key placeholder from an access key.
pub fn access_key_public(access_key: &str) -> String {
    let mut msg = b"odin-pub:".to_vec();
    msg.extend_from_slice(access_key.as_bytes());
    encoding::base64(&crypto::sha256(&msg))
}

/// Derive a deterministic Base64 secret key placeholder from an access key.
pub fn access_key_secret(access_key: &str) -> String {
    let mut msg = b"odin-sec:".to_vec();
    msg.extend_from_slice(access_key.as_bytes());
    encoding::base64(&crypto::sha256(&msg))
}

/// Produce a local JWT string (`header.payload.sig`) signed with HMAC-SHA256 over the
/// local access key. PeerParty's own `odin_room_join` / `odin_room_create` parses the payload.
pub fn sign_local_jwt(access_key: &str, payload_json: &str) -> String {
    let kid = access_key_id(access_key);
    let header = json::Json::obj(vec![
        ("alg", json::Json::str("EdDSA")),
        ("kid", json::Json::str(kid)),
    ])
    .to_string();
    let h_b64 = encoding::base64url(header.as_bytes());
    let p_b64 = encoding::base64url(payload_json.as_bytes());
    let signing_input = format!("{h_b64}.{p_b64}");
    let sig = crypto::hmac_sha256(access_key.as_bytes(), signing_input.as_bytes());
    let s_b64 = encoding::base64url(&sig);
    format!("{signing_input}.{s_b64}")
}

/// Write a UTF-8 string + NUL terminator into a C buffer, returning the byte count written
/// (excluding NUL) or `Err(required_bytes_including_nul)` if the buffer is too small.
pub fn write_c_string(text: &str, buf: *mut u8, buf_len: usize) -> Result<usize, usize> {
    let bytes = text.as_bytes();
    let required = bytes.len() + 1;
    if buf.is_null() || buf_len < required || !crate::sys::win::writable(buf as usize, required) {
        return Err(required);
    }
    // SAFETY: caller validated `buf` is non-null and writable for `required <= buf_len` bytes.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf, bytes.len());
        *buf.add(bytes.len()) = 0;
    }
    Ok(bytes.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_auth_handles_v1_jwt_and_v2_json_envelope() {
        let key = generate_access_key();
        assert_eq!(key.len(), 44);
        let payload = json::Json::obj(vec![
            ("rid", json::Json::str("lobby-alpha")),
            ("uid", json::Json::str("player-7")),
            ("cid", json::Json::str("studio-x")),
        ])
        .to_string();
        let jwt = sign_local_jwt(&key, &payload);

        let parsed = parse_auth(&jwt, "fallback");
        assert_eq!(parsed.room_id, "lobby-alpha");
        assert_eq!(parsed.user_id, "player-7");
        assert_eq!(parsed.customer, "studio-x");
        assert!(parsed.initial_user_data.is_none());

        let env_json = json::Json::obj(vec![
            ("token", json::Json::str(jwt)),
            ("user_data", json::Json::str(encoding::base64(b"hello"))),
            (
                "position",
                json::Json::Arr(vec![
                    json::Json::Num(1.5),
                    json::Json::Num(-2.0),
                    json::Json::Num(3.25),
                ]),
            ),
        ])
        .to_string();
        let parsed2 = parse_auth(&env_json, "fallback");
        assert_eq!(parsed2.room_id, "lobby-alpha");
        assert_eq!(parsed2.user_id, "player-7");
        assert_eq!(
            parsed2.initial_user_data.as_deref(),
            Some(b"hello".as_slice())
        );
        assert_eq!(parsed2.initial_position, Some([1.5, -2.0, 3.25]));
    }

    #[test]
    fn parse_auth_handles_array_rid_and_plain_fallback() {
        let key = generate_access_key();
        let payload = json::Json::obj(vec![(
            "rid",
            json::Json::Arr(vec![
                json::Json::str("room-one"),
                json::Json::str("room-two"),
            ]),
        )])
        .to_string();
        let jwt = sign_local_jwt(&key, &payload);
        let parsed = parse_auth(&jwt, "alice");
        assert_eq!(parsed.room_id, "room-one");
        assert_eq!(parsed.user_id, "alice");
        assert_eq!(parsed.customer, DEFAULT_CUSTOMER);

        let plain = parse_auth("simple-room", "bob");
        assert_eq!(plain.room_id, "simple-room");
        assert_eq!(plain.user_id, "bob");
    }

    #[test]
    fn wire_round_trips_and_rejects_truncated_packets() {
        let h = encode_hello(42, "alice", b"meta", Some([1.0, 2.0, 3.0]));
        let decoded = decode_hello(&h).expect("valid hello");
        assert_eq!(decoded.peer_id, 42);
        assert_eq!(decoded.user_id, "alice");
        assert_eq!(decoded.user_data, b"meta");
        assert_eq!(decoded.pos, Some([1.0, 2.0, 3.0]));
        assert!(decode_hello(&h[..6]).is_none());

        let h_origin = encode_hello(7, "bob", b"", Some([0.0, 0.0, 0.0]));
        assert_eq!(
            decode_hello(&h_origin).expect("origin hello").pos,
            Some([0.0, 0.0, 0.0])
        );
        let h_none = encode_hello(8, "carol", b"", None);
        assert_eq!(decode_hello(&h_none).expect("no-pos hello").pos, None);

        let p = encode_position([10.0, -5.0, 0.5]);
        assert_eq!(decode_position(&p), Some([10.0, -5.0, 0.5]));
        assert!(decode_position(&[wire::POSITION, 1, 2]).is_none());

        let d = encode_v2_datagram(0b101, 99, b"opus-pkt");
        assert_eq!(
            decode_v2_datagram(&d),
            Some((0b101, 99, b"opus-pkt".as_slice()))
        );
        assert!(decode_v2_datagram(&[wire::V2_DATAGRAM, 0]).is_none());

        let s = encode_v2_socket_data(1, -7, 3, b"sock-msg");
        assert_eq!(
            decode_v2_socket_data(&s),
            Some((1, -7, 3, b"sock-msg".as_slice()))
        );
        let r = encode_v2_socket_reset(-7);
        assert_eq!(decode_v2_socket_reset(&r), Some(-7));
    }

    #[test]
    fn proximity_and_audio_helpers_behave_as_expected() {
        assert!(in_proximity_2d(None, Some([100.0, 100.0]), 1.0));
        assert!(in_proximity_2d(Some([0.0, 0.0]), Some([0.5, 0.5]), 1.0));
        assert!(!in_proximity_2d(Some([0.0, 0.0]), Some([2.0, 0.0]), 1.0));
        assert!(in_proximity_2d(Some([0.0, 0.0]), Some([2.0, 0.0]), 0.25));

        let stereo = convert_interleaved_f32(&[0.5, -0.5, 0.25, -0.25], 16_000, 1, 48_000, 2);
        assert_eq!(stereo.len(), 4 * 3 * 2);
        assert!(rms_dbfs(&[0.0; 64]) <= -119.0);
        assert!(rms_dbfs(&[0.5; 64]) > -10.0);

        let mut ring = VecDeque::new();
        push_ring(&mut ring, &[1.0, 2.0, 3.0], 4);
        push_ring(&mut ring, &[4.0, 5.0], 4);
        assert_eq!(
            ring.into_iter().collect::<Vec<_>>(),
            vec![2.0, 3.0, 4.0, 5.0]
        );
    }

    #[test]
    fn convert_interleaved_f32_borrows_same_channel_resample_and_matches_modes() {
        // Same channel count, different sample rate (48 kHz -> 16 kHz, 480 -> 160 frames).
        let mono_48k: Vec<f32> = (0..480).map(|i| i as f32 / 480.0).collect();
        let resampled = convert_interleaved_f32(&mono_48k, 48_000, 1, 16_000, 1);
        assert_eq!(resampled.len(), 160);
        assert!((resampled[0] - 0.0).abs() < 1e-6);
        assert!((resampled[1] - 3.0 / 480.0).abs() < 1e-6);
        assert!((resampled[159] - 477.0 / 480.0).abs() < 1e-6);

        // Same channel count, same rate (including trailing incomplete frame dropped).
        assert_eq!(
            convert_interleaved_f32(&[0.25, -0.25, 0.5], 48_000, 2, 48_000, 2),
            vec![0.25, -0.25]
        );

        // Channel conversion (stereo -> mono) at same rate.
        assert_eq!(
            convert_interleaved_f32(&[0.2, 0.6, -0.4, 0.0], 48_000, 2, 48_000, 1),
            vec![0.4, -0.2]
        );
    }
}
