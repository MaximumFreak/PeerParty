//! Minimal, hardened RFC 6455 WebSocket framing for Companion Screen streaming.
//!
//! Computes `Sec-WebSocket-Accept` with `peerparty_base::sha1`, enforces strict client
//! masking and payload bounds, and sends unmasked server binary frames in a single write
//! syscall (preventing TCP segment splits when paired with `TCP_NODELAY`).

use std::io::{self, IoSlice, Read, Write};
use std::time::{Duration, Instant};

const WS_GUID: &[u8] = b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

/// RFC 6455 opcode: text frame.
pub const OP_TEXT: u8 = 0x1;
/// RFC 6455 opcode: binary frame.
pub const OP_BINARY: u8 = 0x2;
/// RFC 6455 opcode: connection close.
pub const OP_CLOSE: u8 = 0x8;
/// RFC 6455 opcode: ping.
pub const OP_PING: u8 = 0x9;
/// RFC 6455 opcode: pong.
pub const OP_PONG: u8 = 0xA;

/// A single decoded RFC 6455 WebSocket frame from a client.
#[derive(Clone, Debug)]
pub struct WsFrame {
    /// RFC 6455 opcode (`OP_BINARY`, `OP_TEXT`, `OP_PING`, `OP_CLOSE`, ...).
    pub opcode: u8,
    /// Unmasked payload bytes.
    pub payload: Vec<u8>,
}

/// Computes the RFC 6455 `Sec-WebSocket-Accept` header value for a client's `Sec-WebSocket-Key`.
pub fn accept_key(client_key: &str) -> String {
    let mut input = Vec::with_capacity(client_key.len() + WS_GUID.len());
    input.extend_from_slice(client_key.trim().as_bytes());
    input.extend_from_slice(WS_GUID);
    let hash = peerparty_base::sha1::sha1(&input);
    base64_encode(&hash)
}

/// Writes an unmasked server-to-client WebSocket frame using vectored I/O to avoid
/// allocating and copying the payload into a contiguous temporary buffer.
pub fn write_frame<W: Write>(w: &mut W, opcode: u8, payload: &[u8]) -> io::Result<()> {
    let (hdr, hdr_len) = encode_frame_header(opcode, payload.len());
    write_all_vectored(w, hdr.get(..hdr_len).unwrap_or(&hdr), payload)
}

/// Writes an unmasked server-to-client WebSocket frame whose payload is logically
/// `[prefix, payload]` using vectored I/O to avoid allocating or copying `payload`.
pub fn write_frame_with_prefix<W: Write>(
    w: &mut W,
    opcode: u8,
    prefix: &[u8],
    payload: &[u8],
) -> io::Result<()> {
    let len = prefix.len().saturating_add(payload.len());
    let (hdr, hdr_len) = encode_frame_header(opcode, len);
    write_all_vectored_3(w, hdr.get(..hdr_len).unwrap_or(&hdr), prefix, payload)
}

fn encode_frame_header(opcode: u8, len: usize) -> ([u8; 10], usize) {
    let mut hdr = [0u8; 10];
    hdr[0] = 0x80 | (opcode & 0x0F);
    let hdr_len = if len <= 125 {
        hdr[1] = len as u8;
        2
    } else if len <= u16::MAX as usize {
        hdr[1] = 126;
        hdr[2..4].copy_from_slice(&(len as u16).to_be_bytes());
        4
    } else {
        hdr[1] = 127;
        hdr[2..10].copy_from_slice(&(len as u64).to_be_bytes());
        10
    };
    (hdr, hdr_len)
}

fn write_all_vectored_3<W: Write>(
    w: &mut W,
    hdr: &[u8],
    prefix: &[u8],
    payload: &[u8],
) -> io::Result<()> {
    if prefix.is_empty() {
        return write_all_vectored(w, hdr, payload);
    }
    if payload.is_empty() {
        return write_all_vectored(w, hdr, prefix);
    }
    let hdr_len = hdr.len();
    let prefix_end = hdr_len.saturating_add(prefix.len());
    let mut off = 0usize;
    while off < prefix_end {
        let res = if let Some(h_rest) = hdr.get(off..).filter(|h| !h.is_empty()) {
            let bufs = [
                IoSlice::new(h_rest),
                IoSlice::new(prefix),
                IoSlice::new(payload),
            ];
            w.write_vectored(&bufs)
        } else {
            let p_off = off.saturating_sub(hdr_len);
            let p_rest = prefix.get(p_off..).unwrap_or_default();
            let bufs = [IoSlice::new(p_rest), IoSlice::new(payload)];
            w.write_vectored(&bufs)
        };
        match res {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "failed to write whole buffer",
                ));
            }
            Ok(n) => off = off.saturating_add(n),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    let rem = off.saturating_sub(prefix_end);
    if let Some(tail) = payload.get(rem..).filter(|t| !t.is_empty()) {
        w.write_all(tail)
    } else {
        Ok(())
    }
}

fn write_all_vectored<W: Write>(w: &mut W, hdr: &[u8], payload: &[u8]) -> io::Result<()> {
    if payload.is_empty() {
        return w.write_all(hdr);
    }
    let hdr_len = hdr.len();
    let mut off = 0usize;
    while let Some(h_rest) = hdr.get(off..).filter(|h| !h.is_empty()) {
        let bufs = [IoSlice::new(h_rest), IoSlice::new(payload)];
        match w.write_vectored(&bufs) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "failed to write whole buffer",
                ));
            }
            Ok(n) => off = off.saturating_add(n),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    let rem = off.saturating_sub(hdr_len);
    if let Some(tail) = payload.get(rem..).filter(|t| !t.is_empty()) {
        w.write_all(tail)
    } else {
        Ok(())
    }
}

const MAX_CONTINUATION_FRAMES: usize = 64;

/// Reads and unmasks a client-to-server WebSocket message bounded by `max_payload`,
/// reassembling `FIN == 0` fragmented continuation frames (and allowing interleaved
/// control frames per RFC 6455 §5.4). Returns `Ok(None)` cleanly on `WouldBlock` / `TimedOut`.
pub fn read_frame<R: Read>(r: &mut R, max_payload: usize) -> io::Result<Option<WsFrame>> {
    read_frame_with_ping(r, max_payload, |_| {})
}

/// Same as [`read_frame`], invoking `on_ping` for any interleaved `OP_PING` control frame
/// received between fragments of a multi-frame message so callers can reply with `OP_PONG`.
pub fn read_frame_with_ping<R: Read>(
    r: &mut R,
    max_payload: usize,
    mut on_ping: impl FnMut(&[u8]),
) -> io::Result<Option<WsFrame>> {
    let mut payload = Vec::new();
    let Some(opcode) = read_frame_into_inner(
        r,
        max_payload,
        &mut payload,
        None,
        &mut |_, _| {},
        &mut on_ping,
    )?
    else {
        return Ok(None);
    };
    Ok(Some(WsFrame { opcode, payload }))
}

/// Reads and unmasks a client-to-server WebSocket message bounded by `max_payload`,
/// reusing `buf` to avoid per-packet heap allocation on high-rate input streams.
/// Returns `Ok(Some(opcode))` when a complete message is written into `buf`, or `Ok(None)`
/// cleanly on `WouldBlock` / `TimedOut`.
pub fn read_frame_with_ping_into<R: Read>(
    r: &mut R,
    max_payload: usize,
    buf: &mut Vec<u8>,
    mut on_ping: impl FnMut(&[u8]),
) -> io::Result<Option<u8>> {
    read_frame_into_inner(r, max_payload, buf, None, &mut |_, _| {}, &mut on_ping)
}

/// Reads and unmasks a client-to-server WebSocket message bounded by `max_payload` within a
/// strict total wall-clock `timeout`, updating the reader timeout via `set_timeout` before
/// every `read()` inside both continuation/ping loops and frame header/payload reads.
pub fn read_frame_with_deadline<R: Read>(
    r: &mut R,
    max_payload: usize,
    timeout: Duration,
    mut set_timeout: impl FnMut(&R, Duration),
    mut on_ping: impl FnMut(&[u8]),
) -> io::Result<Option<WsFrame>> {
    let mut payload = Vec::new();
    let Some(opcode) = read_frame_into_inner(
        r,
        max_payload,
        &mut payload,
        Some(Instant::now() + timeout),
        &mut set_timeout,
        &mut on_ping,
    )?
    else {
        return Ok(None);
    };
    Ok(Some(WsFrame { opcode, payload }))
}

fn apply_deadline<R: Read>(
    r: &R,
    deadline: Option<Instant>,
    set_timeout: &mut impl FnMut(&R, Duration),
) -> io::Result<()> {
    if let Some(dl) = deadline {
        let now = Instant::now();
        if now >= dl {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "ws read deadline"));
        }
        set_timeout(
            r,
            dl.saturating_duration_since(now)
                .max(Duration::from_millis(1)),
        );
    }
    Ok(())
}

fn read_exact_with_deadline<R: Read>(
    r: &mut R,
    buf: &mut [u8],
    deadline: Option<Instant>,
    set_timeout: &mut impl FnMut(&R, Duration),
) -> io::Result<()> {
    let mut read = 0usize;
    while let Some(dst) = buf.get_mut(read..).filter(|d| !d.is_empty()) {
        apply_deadline(r, deadline, set_timeout)?;
        match r.read(dst) {
            Ok(0) => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "ws closed")),
            Ok(n) => read += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn read_frame_into_inner<R: Read>(
    r: &mut R,
    max_payload: usize,
    payload: &mut Vec<u8>,
    deadline: Option<Instant>,
    set_timeout: &mut impl FnMut(&R, Duration),
    on_ping: &mut impl FnMut(&[u8]),
) -> io::Result<Option<u8>> {
    let Some((fin, opcode, first_len)) =
        read_single_raw_frame_into(r, max_payload, payload, deadline, set_timeout)?
    else {
        return Ok(None);
    };
    payload.truncate(first_len);
    if opcode == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected websocket continuation frame",
        ));
    }
    if fin {
        return Ok(Some(opcode));
    }
    // Control frames (opcode >= 0x8) MUST NOT be fragmented per RFC 6455 §5.5.
    if opcode >= 0x8 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "fragmented websocket control frame",
        ));
    }
    const MAX_INTERLEAVED_CONTROL_FRAMES: usize = 64;
    let mut fragments = 0usize;
    let mut control_frames = 0usize;
    let mut c_data = Vec::new();
    loop {
        apply_deadline(r, deadline, set_timeout)?;
        let remaining = max_payload.saturating_sub(payload.len());
        // Control frames may be up to 125 bytes even when remaining message budget is smaller.
        let Some((c_fin, c_op, c_len)) =
            read_single_raw_frame_into(r, remaining.max(125), &mut c_data, deadline, set_timeout)?
        else {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "timed out awaiting websocket continuation frame",
            ));
        };
        let c_slice = c_data.get(..c_len).unwrap_or(&[]);
        if c_op >= 0x8 {
            control_frames += 1;
            if control_frames > MAX_INTERLEAVED_CONTROL_FRAMES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "too many interleaved websocket control frames",
                ));
            }
            if !c_fin {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "fragmented interleaved websocket control frame",
                ));
            }
            if c_op == OP_CLOSE {
                c_data.truncate(c_len);
                std::mem::swap(payload, &mut c_data);
                return Ok(Some(OP_CLOSE));
            }
            if c_op == OP_PING {
                on_ping(c_slice);
            }
            continue;
        }
        if c_op != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "expected websocket continuation frame",
            ));
        }
        fragments += 1;
        if fragments > MAX_CONTINUATION_FRAMES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "too many websocket continuation frames",
            ));
        }
        if c_slice.len() > remaining {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "websocket frame exceeds limit",
            ));
        }
        payload.extend_from_slice(c_slice);
        if c_fin {
            return Ok(Some(opcode));
        }
    }
}

fn read_single_raw_frame_into<R: Read>(
    r: &mut R,
    max_payload: usize,
    payload: &mut Vec<u8>,
    deadline: Option<Instant>,
    set_timeout: &mut impl FnMut(&R, Duration),
) -> io::Result<Option<(bool, u8, usize)>> {
    let mut head = [0u8; 2];
    match read_header_bytes(r, &mut head, deadline, set_timeout)? {
        FirstByte::WouldBlock => return Ok(None),
        FirstByte::Eof => {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "websocket closed",
            ));
        }
        FirstByte::Got => {}
    }
    let b0 = head.first().copied().unwrap_or(0);
    let b1 = head.get(1).copied().unwrap_or(0);
    let fin = (b0 & 0x80) != 0;
    let opcode = b0 & 0x0F;
    let masked = (b1 & 0x80) != 0;
    let len_code = b1 & 0x7F;
    let payload_len: usize = match len_code {
        0..=125 => usize::from(len_code),
        126 => {
            let mut ext = [0u8; 2];
            read_exact_with_deadline(r, &mut ext, deadline, set_timeout)?;
            usize::from(u16::from_be_bytes(ext))
        }
        // `head[1] & 0x7F` is always in `0..=127`.
        127.. => {
            let mut ext = [0u8; 8];
            read_exact_with_deadline(r, &mut ext, deadline, set_timeout)?;
            let raw = u64::from_be_bytes(ext);
            usize::try_from(raw).unwrap_or(usize::MAX)
        }
    };
    if !masked {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "client websocket frame must be masked",
        ));
    }
    if opcode >= 0x8 && payload_len > 125 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "websocket control frame exceeds 125 bytes",
        ));
    }
    if payload_len > max_payload {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "websocket frame exceeds limit",
        ));
    }
    let mut mask = [0u8; 4];
    read_exact_with_deadline(r, &mut mask, deadline, set_timeout)?;
    if payload.len() < payload_len {
        payload.resize(payload_len, 0);
    }
    if payload_len > 0 {
        let Some(dst) = payload.get_mut(..payload_len) else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "websocket frame buffer error",
            ));
        };
        read_exact_with_deadline(r, dst, deadline, set_timeout)?;
        unmask_payload(dst, mask);
    }
    Ok(Some((fin, opcode, payload_len)))
}

fn unmask_payload(payload: &mut [u8], mask: [u8; 4]) {
    let m32 = u32::from_ne_bytes(mask);
    let m64 = u64::from(m32) | (u64::from(m32) << 32);
    let (chunks, rem) = payload.as_chunks_mut::<8>();
    for chunk in chunks {
        let word = u64::from_ne_bytes(*chunk) ^ m64;
        *chunk = word.to_ne_bytes();
    }
    for (i, b) in rem.iter_mut().enumerate() {
        *b ^= mask.get(i & 3).copied().unwrap_or(0);
    }
}

enum FirstByte {
    Got,
    WouldBlock,
    Eof,
}

fn read_header_bytes<R: Read>(
    r: &mut R,
    head: &mut [u8; 2],
    deadline: Option<Instant>,
    set_timeout: &mut impl FnMut(&R, Duration),
) -> io::Result<FirstByte> {
    loop {
        apply_deadline(r, deadline, set_timeout)?;
        match r.read(head) {
            Ok(0) => return Ok(FirstByte::Eof),
            Ok(1) => {
                if let Some(rest) = head.get_mut(1..2) {
                    read_exact_with_deadline(r, rest, deadline, set_timeout)?;
                }
                return Ok(FirstByte::Got);
            }
            Ok(_) => return Ok(FirstByte::Got),
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::TimedOut =>
            {
                if deadline.is_some() {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "websocket read deadline exceeded",
                    ));
                }
                return Ok(FirstByte::WouldBlock);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let enc = |idx: u32| TABLE.get((idx & 63) as usize).copied().unwrap_or(b'=');
    let (chunks, rem) = bytes.as_chunks::<3>();
    let cap = (chunks.len() + usize::from(!rem.is_empty())) * 4;
    let mut out = Vec::with_capacity(cap);
    for &[a, b, c] in chunks {
        let n = (u32::from(a) << 16) | (u32::from(b) << 8) | u32::from(c);
        out.extend_from_slice(&[enc(n >> 18), enc(n >> 12), enc(n >> 6), enc(n)]);
    }
    match *rem {
        [a] => {
            let n = u32::from(a) << 16;
            out.extend_from_slice(&[enc(n >> 18), enc(n >> 12), b'=', b'=']);
        }
        [a, b] => {
            let n = (u32::from(a) << 16) | (u32::from(b) << 8);
            out.extend_from_slice(&[enc(n >> 18), enc(n >> 12), enc(n >> 6), b'=']);
        }
        _ => {}
    }
    String::from_utf8(out).unwrap_or_default()
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod control_frame_tests {
    use super::*;
    use std::io::Cursor;

    fn push_masked(wire: &mut Vec<u8>, first_byte: u8, mask: [u8; 4], payload: &[u8]) {
        wire.push(first_byte);
        wire.push(0x80 | (payload.len() as u8));
        wire.extend_from_slice(&mask);
        for (i, &b) in payload.iter().enumerate() {
            wire.push(b ^ mask.get(i & 3).copied().unwrap_or(0));
        }
    }

    #[test]
    fn interleaved_ping_allowed_when_remaining_below_125() {
        let mask = [0x11u8, 0x22, 0x33, 0x44];
        let ping_body = b"ping-payload";
        let mut wire = Vec::new();
        // Fragment 1 fills max_payload (3 bytes), leaving remaining == 0.
        push_masked(&mut wire, OP_BINARY, mask, b"abc");
        // Interleaved Ping with 12 bytes (> remaining == 0, <= 125).
        push_masked(&mut wire, 0x80 | OP_PING, mask, ping_body);
        // Final empty continuation frame completes the message.
        push_masked(&mut wire, 0x80, mask, b"");

        let mut seen_ping = Vec::new();
        let mut cur = Cursor::new(wire);
        let frame = read_frame_with_ping(&mut cur, 3, |p| seen_ping.extend_from_slice(p))
            .expect("read fragmented with interleaved ping")
            .expect("frame");
        assert_eq!(frame.opcode, OP_BINARY);
        assert_eq!(frame.payload, b"abc");
        assert_eq!(seen_ping, ping_body);

        // An oversized continuation frame when remaining == 0 must still be rejected.
        let mut bad = Vec::new();
        push_masked(&mut bad, OP_BINARY, mask, b"abc");
        push_masked(&mut bad, 0x80, mask, b"x");
        let mut bad_cur = Cursor::new(bad);
        let err = read_frame(&mut bad_cur, 3).expect_err("oversized continuation must fail");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn interleaved_pings_do_not_consume_continuation_budget() {
        let mask = [0x55u8, 0x66, 0x77, 0x88];
        let mut wire = Vec::new();
        push_masked(&mut wire, OP_BINARY, mask, b"ab");
        // Send MAX_CONTINUATION_FRAMES interleaved pings (combined with continuations > 64).
        for i in 0..MAX_CONTINUATION_FRAMES {
            push_masked(&mut wire, 0x80 | OP_PING, mask, &[i as u8]);
        }
        push_masked(&mut wire, 0x00, mask, b"cd");
        push_masked(&mut wire, 0x80, mask, b"ef");

        let mut pings = 0usize;
        let mut cur = Cursor::new(wire);
        let frame = read_frame_with_ping(&mut cur, 64, |_| pings += 1)
            .expect("fragmented message with interleaved pings should succeed")
            .expect("frame");
        assert_eq!(frame.opcode, OP_BINARY);
        assert_eq!(frame.payload, b"abcdef");
        assert_eq!(pings, MAX_CONTINUATION_FRAMES);

        // Exceeding the separate interleaved control-frame cap must still fail.
        let mut spam = Vec::new();
        push_masked(&mut spam, OP_BINARY, mask, b"a");
        for _ in 0..=MAX_CONTINUATION_FRAMES {
            push_masked(&mut spam, 0x80 | OP_PING, mask, b"p");
        }
        push_masked(&mut spam, 0x80, mask, b"b");
        let mut spam_cur = Cursor::new(spam);
        let err = read_frame(&mut spam_cur, 64).expect_err("excessive interleaved pings must fail");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }
}
