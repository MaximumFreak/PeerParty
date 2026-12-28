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
    write_all_vectored(w, &hdr[..hdr_len], payload)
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
    write_all_vectored_3(w, &hdr[..hdr_len], prefix, payload)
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
        let res = if off < hdr_len {
            let bufs = [
                IoSlice::new(&hdr[off..]),
                IoSlice::new(prefix),
                IoSlice::new(payload),
            ];
            w.write_vectored(&bufs)
        } else {
            let p_off = off - hdr_len;
            let bufs = [IoSlice::new(&prefix[p_off..]), IoSlice::new(payload)];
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
    let rem = off - prefix_end;
    if rem < payload.len() {
        w.write_all(&payload[rem..])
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
    while off < hdr_len {
        let bufs = [IoSlice::new(&hdr[off..]), IoSlice::new(payload)];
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
    let rem = off - hdr_len;
    if rem < payload.len() {
        w.write_all(&payload[rem..])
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
    read_frame_inner(r, max_payload, None, &mut |_, _| {}, &mut on_ping)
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
    read_frame_inner(
        r,
        max_payload,
        Some(Instant::now() + timeout),
        &mut set_timeout,
        &mut on_ping,
    )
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
    while read < buf.len() {
        apply_deadline(r, deadline, set_timeout)?;
        match r.read(&mut buf[read..]) {
            Ok(0) => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "ws closed")),
            Ok(n) => read += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn read_frame_inner<R: Read>(
    r: &mut R,
    max_payload: usize,
    deadline: Option<Instant>,
    set_timeout: &mut impl FnMut(&R, Duration),
    on_ping: &mut impl FnMut(&[u8]),
) -> io::Result<Option<WsFrame>> {
    let Some((fin, opcode, mut payload)) =
        read_single_raw_frame(r, max_payload, deadline, set_timeout)?
    else {
        return Ok(None);
    };
    if opcode == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected websocket continuation frame",
        ));
    }
    if fin {
        return Ok(Some(WsFrame { opcode, payload }));
    }
    // Control frames (opcode >= 0x8) MUST NOT be fragmented per RFC 6455 §5.5.
    if opcode >= 0x8 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "fragmented websocket control frame",
        ));
    }
    let mut fragments = 0usize;
    loop {
        apply_deadline(r, deadline, set_timeout)?;
        fragments += 1;
        if fragments > MAX_CONTINUATION_FRAMES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "too many websocket continuation frames",
            ));
        }
        let remaining = max_payload.saturating_sub(payload.len());
        let Some((c_fin, c_op, c_data)) =
            read_single_raw_frame(r, remaining, deadline, set_timeout)?
        else {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "timed out awaiting websocket continuation frame",
            ));
        };
        if c_op >= 0x8 {
            if !c_fin {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "fragmented interleaved websocket control frame",
                ));
            }
            if c_op == OP_CLOSE {
                return Ok(Some(WsFrame {
                    opcode: OP_CLOSE,
                    payload: c_data,
                }));
            }
            if c_op == OP_PING {
                on_ping(&c_data);
            }
            continue;
        }
        if c_op != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "expected websocket continuation frame",
            ));
        }
        payload.extend_from_slice(&c_data);
        if c_fin {
            return Ok(Some(WsFrame { opcode, payload }));
        }
    }
}

fn read_single_raw_frame<R: Read>(
    r: &mut R,
    max_payload: usize,
    deadline: Option<Instant>,
    set_timeout: &mut impl FnMut(&R, Duration),
) -> io::Result<Option<(bool, u8, Vec<u8>)>> {
    let mut head = [0u8; 2];
    match read_first_byte(r, &mut head[0], deadline, set_timeout)? {
        FirstByte::WouldBlock => return Ok(None),
        FirstByte::Eof => {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "websocket closed",
            ));
        }
        FirstByte::Got => {}
    }
    read_exact_with_deadline(r, &mut head[1..2], deadline, set_timeout)?;
    let fin = (head[0] & 0x80) != 0;
    let opcode = head[0] & 0x0F;
    let masked = (head[1] & 0x80) != 0;
    let len_code = head[1] & 0x7F;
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
    let mut payload = vec![0u8; payload_len];
    if payload_len > 0 {
        read_exact_with_deadline(r, &mut payload, deadline, set_timeout)?;
        unmask_payload(&mut payload, mask);
    }
    Ok(Some((fin, opcode, payload)))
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
        *b ^= mask[i & 3];
    }
}

enum FirstByte {
    Got,
    WouldBlock,
    Eof,
}

fn read_first_byte<R: Read>(
    r: &mut R,
    out: &mut u8,
    deadline: Option<Instant>,
    set_timeout: &mut impl FnMut(&R, Duration),
) -> io::Result<FirstByte> {
    let mut one = [0u8; 1];
    loop {
        apply_deadline(r, deadline, set_timeout)?;
        match r.read(&mut one) {
            Ok(0) => return Ok(FirstByte::Eof),
            Ok(_) => {
                *out = one[0];
                return Ok(FirstByte::Got);
            }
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
    let (chunks, rem) = bytes.as_chunks::<3>();
    let cap = (chunks.len() + usize::from(!rem.is_empty())) * 4;
    let mut out = Vec::with_capacity(cap);
    for &[a, b, c] in chunks {
        let n = (u32::from(a) << 16) | (u32::from(b) << 8) | u32::from(c);
        out.extend_from_slice(&[
            TABLE[(n >> 18) as usize & 63],
            TABLE[(n >> 12) as usize & 63],
            TABLE[(n >> 6) as usize & 63],
            TABLE[n as usize & 63],
        ]);
    }
    match *rem {
        [a] => {
            let n = u32::from(a) << 16;
            out.extend_from_slice(&[
                TABLE[(n >> 18) as usize & 63],
                TABLE[(n >> 12) as usize & 63],
                b'=',
                b'=',
            ]);
        }
        [a, b] => {
            let n = (u32::from(a) << 16) | (u32::from(b) << 8);
            out.extend_from_slice(&[
                TABLE[(n >> 18) as usize & 63],
                TABLE[(n >> 12) as usize & 63],
                TABLE[(n >> 6) as usize & 63],
                b'=',
            ]);
        }
        _ => {}
    }
    String::from_utf8(out).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn rfc6455_accept_key_vector() {
        assert_eq!(
            accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn base64_encode_matches_rfc_4648_and_full_byte_range() {
        let legacy = |bytes: &[u8]| {
            const TABLE: &[u8; 64] =
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
            for chunk in bytes.chunks(3) {
                let b0 = u32::from(chunk[0]);
                let b1 = if chunk.len() > 1 {
                    u32::from(chunk[1])
                } else {
                    0
                };
                let b2 = if chunk.len() > 2 {
                    u32::from(chunk[2])
                } else {
                    0
                };
                let n = (b0 << 16) | (b1 << 8) | b2;
                out.push(TABLE[((n >> 18) & 63) as usize] as char);
                out.push(TABLE[((n >> 12) & 63) as usize] as char);
                out.push(if chunk.len() > 1 {
                    TABLE[((n >> 6) & 63) as usize] as char
                } else {
                    '='
                });
                out.push(if chunk.len() > 2 {
                    TABLE[(n & 63) as usize] as char
                } else {
                    '='
                });
            }
            out
        };
        for (plain, enc) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64_encode(plain.as_bytes()), enc);
        }
        assert_eq!(base64_encode(&[0xfb]), "+w==");
        assert_eq!(base64_encode(&[0xfb, 0xff]), "+/8=");
        assert_eq!(base64_encode(&[0xfb, 0xef, 0xff]), "++//");
        let full: Vec<u8> = (0u8..=255).collect();
        assert_eq!(base64_encode(&full), legacy(&full));
    }

    #[test]
    fn reads_masked_client_frame_and_writes_server_frame() {
        let mask = [0x37u8, 0xFA, 0x21, 0x3D];
        let plain = b"Hello";
        let mut wire = vec![0x82, 0x80 | (plain.len() as u8)];
        wire.extend_from_slice(&mask);
        for (i, &b) in plain.iter().enumerate() {
            wire.push(b ^ mask[i & 3]);
        }
        let mut cur = Cursor::new(wire);
        let f = read_frame(&mut cur, 1024)
            .expect("read")
            .expect("some frame");
        assert_eq!(f.opcode, OP_BINARY);
        assert_eq!(f.payload, plain);

        let mut out = Vec::new();
        write_frame(&mut out, OP_BINARY, b"world").expect("write");
        assert_eq!(out, &[0x82, 0x05, b'w', b'o', b'r', b'l', b'd']);
    }

    #[test]
    fn reassembles_fragmented_continuation_frames() {
        let mask = [0x11u8, 0x22, 0x33, 0x44];
        let mut wire = Vec::new();
        // Fragment 1: FIN=0, opcode=OP_BINARY, "foo"
        wire.extend_from_slice(&[OP_BINARY, 0x80 | 3]);
        wire.extend_from_slice(&mask);
        for (i, &b) in b"foo".iter().enumerate() {
            wire.push(b ^ mask[i & 3]);
        }
        // Interleaved Ping control frame (RFC 6455 §5.4) between fragments.
        wire.extend_from_slice(&[0x80 | OP_PING, 0x80]);
        wire.extend_from_slice(&mask);
        // Fragment 2: FIN=1, opcode=0 (continuation), "bar"
        wire.extend_from_slice(&[0x80, 0x80 | 3]);
        wire.extend_from_slice(&mask);
        for (i, &b) in b"bar".iter().enumerate() {
            wire.push(b ^ mask[i & 3]);
        }
        let mut cur = Cursor::new(wire);
        let f = read_frame(&mut cur, 16)
            .expect("read fragmented")
            .expect("frame");
        assert_eq!(f.opcode, OP_BINARY);
        assert_eq!(f.payload, b"foobar");

        // Unbounded empty continuation frames must be rejected.
        let mut spam = Vec::new();
        spam.extend_from_slice(&[OP_BINARY, 0x80]);
        spam.extend_from_slice(&mask);
        for _ in 0..=MAX_CONTINUATION_FRAMES {
            spam.extend_from_slice(&[0x00, 0x80]);
            spam.extend_from_slice(&mask);
        }
        let mut spam_cur = Cursor::new(spam);
        assert!(read_frame(&mut spam_cur, 16).is_err());
    }

    fn unmask_reference(payload: &mut [u8], mask: [u8; 4]) {
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= mask[i & 3];
        }
    }

    #[test]
    fn unmask_payload_matches_reference_across_lengths_and_masks() {
        let lengths = [0usize, 1, 2, 3, 4, 7, 8, 9, 15, 16, 4097, 65_536];
        let masks = [[0x12u8, 0x34, 0x56, 0x78], [0xFF, 0x00, 0xAA, 0x55]];
        for mask in masks {
            for len in lengths {
                let original: Vec<u8> = (0..len)
                    .map(|i| (i.wrapping_mul(37).wrapping_add(13)) as u8)
                    .collect();
                let mut fast = original.clone();
                let mut expected = original.clone();
                unmask_payload(&mut fast, mask);
                unmask_reference(&mut expected, mask);
                assert_eq!(fast, expected, "mismatch for len={len}, mask={mask:?}");

                // Roundtrip idempotence: unmask(unmask(x)) == x.
                unmask_payload(&mut fast, mask);
                assert_eq!(
                    fast, original,
                    "roundtrip failed for len={len}, mask={mask:?}"
                );
            }
        }
    }

    #[test]
    fn unmask_payload_handles_unaligned_subslices() {
        let mask = [0x12u8, 0x34, 0x56, 0x78];
        for offset in [1usize, 3] {
            let mut buf: Vec<u8> = (0usize..128)
                .map(|i| (i.wrapping_mul(53).wrapping_add(7)) as u8)
                .collect();
            let orig = buf.clone();
            let mut expected = buf.clone();
            unmask_payload(&mut buf[offset..], mask);
            unmask_reference(&mut expected[offset..], mask);
            assert_eq!(buf, expected, "mismatch for offset={offset}");

            unmask_payload(&mut buf[offset..], mask);
            assert_eq!(buf, orig, "roundtrip failed for offset={offset}");
        }
    }

    fn reference_write_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
        let len = payload.len();
        let mut out = Vec::with_capacity(10 + len);
        out.push(0x80 | (opcode & 0x0F));
        if len <= 125 {
            out.push(len as u8);
        } else if len <= u16::MAX as usize {
            out.push(126);
            out.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            out.push(127);
            out.extend_from_slice(&(len as u64).to_be_bytes());
        }
        out.extend_from_slice(payload);
        out
    }

    struct ScriptedWriter {
        out: Vec<u8>,
        steps: std::collections::VecDeque<io::Result<usize>>,
        vectored_calls: usize,
        write_calls: usize,
    }

    impl ScriptedWriter {
        fn new(steps: Vec<io::Result<usize>>) -> Self {
            Self {
                out: Vec::new(),
                steps: steps.into_iter().collect(),
                vectored_calls: 0,
                write_calls: 0,
            }
        }

        fn copy_from_slices(&mut self, bufs: &[IoSlice<'_>], limit: usize) -> usize {
            let mut rem = limit;
            let mut written = 0usize;
            for slice in bufs {
                if rem == 0 {
                    break;
                }
                let take = slice.len().min(rem);
                self.out.extend_from_slice(&slice[..take]);
                written += take;
                rem -= take;
            }
            written
        }
    }

    impl Write for ScriptedWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.write_calls += 1;
            if let Some(step) = self.steps.pop_front() {
                let n = step?;
                let take = n.min(buf.len());
                self.out.extend_from_slice(&buf[..take]);
                return Ok(take);
            }
            self.out.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn write_vectored(&mut self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
            self.vectored_calls += 1;
            if let Some(step) = self.steps.pop_front() {
                let n = step?;
                return Ok(self.copy_from_slices(bufs, n));
            }
            let total: usize = bufs.iter().map(|s| s.len()).sum();
            Ok(self.copy_from_slices(bufs, total))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn write_frame_matches_reference_for_all_header_sizes() {
        let cases = [
            (OP_PING, 0usize),
            (OP_TEXT, 1),
            (OP_BINARY, 125),
            (OP_BINARY, 126),
            (OP_BINARY, 65_535),
            (OP_BINARY, 65_536),
            (OP_BINARY, 70_000),
        ];
        for (opcode, len) in cases {
            let payload: Vec<u8> = (0..len)
                .map(|i| (i.wrapping_mul(31).wrapping_add(7)) as u8)
                .collect();
            let mut got = Vec::new();
            let res = write_frame(&mut got, opcode, &payload);
            assert!(res.is_ok(), "write_frame failed for len={len}: {res:?}");
            let expected = reference_write_frame(opcode, &payload);
            assert_eq!(got, expected, "frame mismatch for len={len}");
        }
    }

    #[test]
    fn write_frame_empty_payload_skips_vectored_write() {
        let mut w = ScriptedWriter::new(Vec::new());
        let res = write_frame(&mut w, OP_PONG, &[]);
        assert!(res.is_ok(), "empty write failed: {res:?}");
        assert_eq!(w.vectored_calls, 0);
        assert_eq!(w.write_calls, 1);
        assert_eq!(w.out, &[0x80 | OP_PONG, 0x00]);
    }

    #[test]
    fn write_frame_handles_partial_vectored_writes_and_interrupted() {
        let payload: Vec<u8> = (0..200u8).collect();
        let expected = reference_write_frame(OP_BINARY, &payload);

        // 4-byte header (len=200): Interrupted, 1B, Interrupted, 3B (completes hdr),
        // then partial payload writes with an Interrupted in between.
        let mut w = ScriptedWriter::new(vec![
            Err(io::Error::new(io::ErrorKind::Interrupted, "retry hdr 1")),
            Ok(1),
            Err(io::Error::new(io::ErrorKind::Interrupted, "retry hdr 2")),
            Ok(3),
            Ok(17),
            Err(io::Error::new(io::ErrorKind::Interrupted, "retry body")),
            Ok(50),
        ]);
        let res = write_frame(&mut w, OP_BINARY, &payload);
        assert!(res.is_ok(), "partial hdr+body write failed: {res:?}");
        assert_eq!(w.out, expected);
        assert!(w.vectored_calls >= 2);

        // Partial write crossing header/payload boundary (4B hdr + 12B payload in one call).
        let mut w2 = ScriptedWriter::new(vec![Ok(16), Ok(25)]);
        let res2 = write_frame(&mut w2, OP_BINARY, &payload);
        assert!(res2.is_ok(), "boundary-crossing write failed: {res2:?}");
        assert_eq!(w2.out, expected);
        assert_eq!(w2.vectored_calls, 1);
    }

    #[test]
    fn write_frame_returns_write_zero_on_zero_progress() {
        let mut w = ScriptedWriter::new(vec![Ok(0)]);
        let err = write_frame(&mut w, OP_BINARY, b"abc");
        assert!(
            matches!(&err, Err(e) if e.kind() == io::ErrorKind::WriteZero),
            "expected WriteZero, got {err:?}"
        );

        let mut w_empty = ScriptedWriter::new(vec![Ok(0)]);
        let err_empty = write_frame(&mut w_empty, OP_PING, &[]);
        assert!(
            matches!(&err_empty, Err(e) if e.kind() == io::ErrorKind::WriteZero),
            "expected WriteZero for empty payload, got {err_empty:?}"
        );
    }

    #[test]
    fn write_frame_with_prefix_matches_write_frame_parity() {
        let cases: &[(&[u8], usize)] = &[
            (&[], 0),
            (&[], 125),
            (&[], 126),
            (&[0xAA; 22], 0),
            (&[0xBB; 22], 1),
            (&[0xCC; 22], 103),
            (&[0xDD; 22], 104),
            (&[0xEE; 22], 65_513),
            (&[0x11; 22], 65_514),
            (&[0x22; 22], 70_000),
        ];
        for (prefix, payload_len) in cases {
            let payload: Vec<u8> = (0..*payload_len)
                .map(|i| (i.wrapping_mul(37).wrapping_add(11)) as u8)
                .collect();
            let mut combined = Vec::with_capacity(prefix.len() + payload.len());
            combined.extend_from_slice(prefix);
            combined.extend_from_slice(&payload);

            let mut expected = Vec::new();
            let res_ref = write_frame(&mut expected, OP_BINARY, &combined);
            assert!(
                res_ref.is_ok(),
                "write_frame failed for prefix={} payload={payload_len}: {res_ref:?}",
                prefix.len()
            );

            let mut got = Vec::new();
            let res = write_frame_with_prefix(&mut got, OP_BINARY, prefix, &payload);
            assert!(
                res.is_ok(),
                "write_frame_with_prefix failed for prefix={} payload={payload_len}: {res:?}",
                prefix.len()
            );
            assert_eq!(
                got,
                expected,
                "wire mismatch for prefix={} payload={payload_len}",
                prefix.len()
            );
        }
    }

    #[test]
    fn write_frame_with_prefix_handles_partial_vectored_writes_and_interrupted() {
        let prefix: [u8; 22] = std::array::from_fn(|i| (i as u8).wrapping_mul(7).wrapping_add(3));
        let payload: Vec<u8> = (0..200u8).map(|i| i.wrapping_mul(19)).collect();
        let mut combined = Vec::with_capacity(prefix.len() + payload.len());
        combined.extend_from_slice(&prefix);
        combined.extend_from_slice(&payload);
        let expected = reference_write_frame(OP_BINARY, &combined);

        // Short writes across all 3 slice boundaries (4B ws hdr, 22B prefix, 200B payload)
        // with Interrupted errors interspersed.
        let mut steps = Vec::new();
        for n in [1, 2, 1, 3, 5, 4, 7, 3, 1, 6, 2, 4, 7, 5, 3, 7] {
            steps.push(Err(io::Error::new(io::ErrorKind::Interrupted, "retry")));
            steps.push(Ok(n));
        }
        let mut w = ScriptedWriter::new(steps);
        let res = write_frame_with_prefix(&mut w, OP_BINARY, &prefix, &payload);
        assert!(res.is_ok(), "partial 3-slice write failed: {res:?}");
        assert_eq!(w.out, expected);
        assert!(w.vectored_calls >= 3);

        // Single partial write spanning ws hdr + part of prefix (4B + 10B = 14B),
        // then another spanning rest of prefix + part of payload (12B + 18B = 30B).
        let mut w2 = ScriptedWriter::new(vec![Ok(14), Ok(30), Ok(25)]);
        let res2 = write_frame_with_prefix(&mut w2, OP_BINARY, &prefix, &payload);
        assert!(
            res2.is_ok(),
            "boundary-spanning 3-slice write failed: {res2:?}"
        );
        assert_eq!(w2.out, expected);
        assert_eq!(w2.vectored_calls, 2);

        // WriteZero must be surfaced immediately.
        let mut w3 = ScriptedWriter::new(vec![Ok(0)]);
        let err = write_frame_with_prefix(&mut w3, OP_BINARY, &prefix, &payload);
        assert!(
            matches!(&err, Err(e) if e.kind() == io::ErrorKind::WriteZero),
            "expected WriteZero, got {err:?}"
        );
    }

    fn encode_masked_client_frame(opcode: u8, mask: [u8; 4], payload: &[u8]) -> Vec<u8> {
        let len = payload.len();
        let mut wire = Vec::with_capacity(14 + len);
        wire.push(0x80 | (opcode & 0x0F));
        if len <= 125 {
            wire.push(0x80 | (len as u8));
        } else if len <= u16::MAX as usize {
            wire.push(0x80 | 126);
            wire.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            wire.push(0x80 | 127);
            wire.extend_from_slice(&(len as u64).to_be_bytes());
        }
        wire.extend_from_slice(&mask);
        for (i, &b) in payload.iter().enumerate() {
            wire.push(b ^ mask[i & 3]);
        }
        wire
    }

    struct ScriptedReader {
        steps: std::collections::VecDeque<io::Result<Vec<u8>>>,
    }

    impl Read for ScriptedReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let Some(step) = self.steps.pop_front() else {
                return Ok(0);
            };
            let chunk = step?;
            if chunk.len() <= buf.len() {
                buf[..chunk.len()].copy_from_slice(&chunk);
                Ok(chunk.len())
            } else {
                let (head, tail) = chunk.split_at(buf.len());
                buf.copy_from_slice(head);
                self.steps.push_front(Ok(tail.to_vec()));
                Ok(buf.len())
            }
        }
    }

    #[test]
    fn read_frame_over_bufreader_chained_leftover_handles_frames_wouldblock_and_eof() {
        let p1 = b"first";
        let p2: Vec<u8> = (0..180u8).map(|i| i.wrapping_mul(13)).collect();
        let p3 = b"after-timeout";

        let f1 = encode_masked_client_frame(OP_BINARY, [0x12, 0x34, 0x56, 0x78], p1);
        let f2 = encode_masked_client_frame(OP_BINARY, [0xAA, 0xBB, 0xCC, 0xDD], &p2);
        let f3 = encode_masked_client_frame(OP_TEXT, [0x01, 0x02, 0x03, 0x04], p3);

        // Split the first frame right across the `leftover` / reader boundary.
        let (leftover, f1_rest) = f1.split_at(3);
        let mut rest = Vec::with_capacity(f1_rest.len() + f2.len());
        rest.extend_from_slice(f1_rest);
        rest.extend_from_slice(&f2);

        let reader = ScriptedReader {
            steps: std::collections::VecDeque::from([
                Ok(rest),
                Err(io::Error::new(io::ErrorKind::WouldBlock, "poll stop")),
                Ok(f3),
            ]),
        };
        let mut buffered = io::BufReader::new(Cursor::new(leftover.to_vec()).chain(reader));

        let Ok(Some(got1)) = read_frame(&mut buffered, 1024) else {
            panic!("expected first frame split across leftover boundary");
        };
        assert_eq!(got1.opcode, OP_BINARY);
        assert_eq!(got1.payload, p1);

        let Ok(Some(got2)) = read_frame(&mut buffered, 1024) else {
            panic!("expected back-to-back extended-length masked frame");
        };
        assert_eq!(got2.opcode, OP_BINARY);
        assert_eq!(got2.payload, p2);

        let Ok(None) = read_frame(&mut buffered, 1024) else {
            panic!("expected Ok(None) on WouldBlock between frames");
        };

        let Ok(Some(got3)) = read_frame(&mut buffered, 1024) else {
            panic!("expected frame after WouldBlock");
        };
        assert_eq!(got3.opcode, OP_TEXT);
        assert_eq!(got3.payload, p3);

        let eof = read_frame(&mut buffered, 1024);
        assert!(
            matches!(&eof, Err(e) if e.kind() == io::ErrorKind::UnexpectedEof),
            "expected UnexpectedEof on clean stream end, got {eof:?}"
        );
    }

    #[test]
    fn read_frame_with_deadline_enforces_total_budget() {
        struct Slow(Duration);
        impl Read for Slow {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                std::thread::sleep(self.0);
                buf[0] = 0x81;
                Ok(1)
            }
        }
        let mut t = Vec::new();
        let err = read_frame_with_deadline(
            &mut Slow(Duration::from_millis(25)),
            1024,
            Duration::from_millis(60),
            |_, r| t.push(r),
            |_| {},
        )
        .expect_err("expected TimedOut when slow reader exceeds deadline");
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(t.len() >= 2 && t.iter().all(|d| !d.is_zero()) && t[t.len() - 1] < t[0]);
    }
}
