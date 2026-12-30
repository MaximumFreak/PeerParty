//! EA Blaze Fire / Fire2 binary framing over TCP / TLS streams.
//!
//! Wire layout (big-endian):
//! - `[0..2]`  `length_lo: u16`
//! - `[2..4]`  `component: u16`
//! - `[4..6]`  `command: u16`
//! - `[6..8]`  `error: u16`
//! - `[8]`     `msg_type << 4` (0=Request, 1=Response, 2=Notify, 3=Error, 4=Ping, 5=PingReply)
//! - `[9]`     `options << 4` (`0x10` = jumbo frame: 2 extra `length_hi: u16` bytes follow)
//! - `[10..12]` `seq: u16` (message ID)

use std::io::{self, Read, Write};
use std::time::{Duration, Instant};

/// Standard Fire2 header length in bytes.
pub const HEADER_LEN: usize = 12;
/// Options bit indicating a 2-byte `length_hi` extension follows the 12-byte header.
pub const OPT_JUMBO_FRAME: u8 = 0x10;
/// Hard cap on a single Blaze frame payload (512 KiB).
pub const MAX_FRAME_PAYLOAD: usize = 512 * 1024;
/// Maximum time to wait for remaining bytes once a Fire2 frame has started arriving.
const MID_FRAME_TIMEOUT: Duration = Duration::from_secs(10);

/// Blaze Fire2 message type nibble.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum MsgType {
    /// Client-to-server RPC request.
    Request = 0,
    /// Server-to-client RPC response.
    Response = 1,
    /// Asynchronous server notification.
    Notify = 2,
    /// RPC error reply.
    Error = 3,
    /// Keepalive ping request.
    Ping = 4,
    /// Keepalive ping reply.
    PingReply = 5,
}

impl MsgType {
    /// Decodes a message type from the upper nibble of wire header byte 8.
    pub fn from_wire(byte: u8) -> Option<Self> {
        match byte >> 4 {
            0 => Some(Self::Request),
            1 => Some(Self::Response),
            2 => Some(Self::Notify),
            3 => Some(Self::Error),
            4 => Some(Self::Ping),
            5 => Some(Self::PingReply),
            _ => None,
        }
    }

    /// Encodes the message type into the upper nibble of wire header byte 8.
    pub fn to_wire(self) -> u8 {
        (self as u8) << 4
    }
}

/// A single decoded or outgoing Blaze Fire2 frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FireFrame {
    /// Blaze component identifier.
    pub component: u16,
    /// Command identifier within `component`.
    pub command: u16,
    /// Blaze error code (`0` on success).
    pub error: u16,
    /// Fire2 message type nibble.
    pub msg_type: MsgType,
    /// Message sequence identifier correlating requests and responses.
    pub seq: u16,
    /// Encoded TDF payload bytes.
    pub payload: Vec<u8>,
}

impl FireFrame {
    /// Builds a `Response` frame correlated with `req`.
    pub fn response(req: &FireFrame, payload: Vec<u8>) -> Self {
        Self {
            component: req.component,
            command: req.command,
            error: 0,
            msg_type: MsgType::Response,
            seq: req.seq,
            payload,
        }
    }

    /// Builds an `Error` reply frame correlated with `req`.
    pub fn error_reply(req: &FireFrame, error: u16, payload: Vec<u8>) -> Self {
        Self {
            component: req.component,
            command: req.command,
            error,
            msg_type: MsgType::Error,
            seq: req.seq,
            payload,
        }
    }

    /// Builds an unsolicited server `Notify` frame.
    pub fn notify(component: u16, command: u16, payload: Vec<u8>) -> Self {
        Self {
            component,
            command,
            error: 0,
            msg_type: MsgType::Notify,
            seq: 0,
            payload,
        }
    }

    /// Builds a `PingReply` frame correlated with `req`.
    pub fn ping_reply(req: &FireFrame) -> Self {
        Self {
            component: req.component,
            command: req.command,
            error: 0,
            msg_type: MsgType::PingReply,
            seq: req.seq,
            payload: Vec::new(),
        }
    }

    /// Encodes the frame into wire bytes (using jumbo extension automatically if > 65535 bytes).
    pub fn encode(&self) -> Vec<u8> {
        let len = self.payload.len();
        let jumbo = len > u16::MAX as usize;
        let len_lo = (len & 0xFFFF) as u16;
        let options = if jumbo { OPT_JUMBO_FRAME } else { 0 };
        let mut out = Vec::with_capacity(HEADER_LEN + if jumbo { 2 } else { 0 } + len);
        out.extend_from_slice(&len_lo.to_be_bytes());
        out.extend_from_slice(&self.component.to_be_bytes());
        out.extend_from_slice(&self.command.to_be_bytes());
        out.extend_from_slice(&self.error.to_be_bytes());
        out.push(self.msg_type.to_wire());
        out.push(options);
        out.extend_from_slice(&self.seq.to_be_bytes());
        if jumbo {
            let len_hi = ((len >> 16) & 0xFFFF) as u16;
            out.extend_from_slice(&len_hi.to_be_bytes());
        }
        out.extend_from_slice(&self.payload);
        out
    }

    /// Parses a complete frame from a byte slice, returning `(frame, bytes_consumed)`.
    pub fn parse(buf: &[u8]) -> Option<(Self, usize)> {
        let (hdr, rest) = buf.split_first_chunk::<HEADER_LEN>()?;
        let len_lo = u16::from_be_bytes([hdr[0], hdr[1]]) as usize;
        let component = u16::from_be_bytes([hdr[2], hdr[3]]);
        let command = u16::from_be_bytes([hdr[4], hdr[5]]);
        let error = u16::from_be_bytes([hdr[6], hdr[7]]);
        let msg_type = MsgType::from_wire(hdr[8])?;
        let options = hdr[9];
        let seq = u16::from_be_bytes([hdr[10], hdr[11]]);

        let (payload_len, header_end) = if (options & OPT_JUMBO_FRAME) != 0 {
            let (hi, _) = rest.split_first_chunk::<2>()?;
            let len_hi = u16::from_be_bytes(*hi) as usize;
            ((len_hi << 16) | len_lo, HEADER_LEN + 2)
        } else {
            (len_lo, HEADER_LEN)
        };

        if payload_len > MAX_FRAME_PAYLOAD {
            return None;
        }
        let total = header_end.checked_add(payload_len)?;
        let payload = buf.get(header_end..total)?.to_vec();
        Some((
            Self {
                component,
                command,
                error,
                msg_type,
                seq,
                payload,
            },
            total,
        ))
    }

    /// Reads one Fire2 frame from a stream. Returns `Ok(None)` on clean EOF at frame boundary.
    ///
    /// Returns `WouldBlock`/`TimedOut` only when zero bytes of a frame have been read; once at
    /// least one byte of a header has arrived, continues reading until `MID_FRAME_TIMEOUT` so a
    /// short poll timeout never discards partial frame bytes and desynchronizes the stream.
    pub fn read_from<R: Read>(reader: &mut R) -> io::Result<Option<Self>> {
        let mut hdr = [0u8; HEADER_LEN];
        let mut read = 0usize;
        let mut deadline: Option<Instant> = None;
        while read < HEADER_LEN {
            let Some(tail) = hdr.get_mut(read..) else {
                break;
            };
            match reader.read(tail) {
                Ok(0) => {
                    if read == 0 {
                        return Ok(None);
                    }
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "truncated blaze frame header",
                    ));
                }
                Ok(n) => {
                    read += n;
                    if deadline.is_none() {
                        deadline = Some(Instant::now() + MID_FRAME_TIMEOUT);
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e)
                    if read > 0
                        && matches!(
                            e.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                        ) =>
                {
                    if deadline.is_some_and(|d| Instant::now() >= d) {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "timed out mid blaze frame header",
                        ));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(2));
                    continue;
                }
                Err(e) => return Err(e),
            }
        }
        let deadline = deadline.unwrap_or_else(|| Instant::now() + MID_FRAME_TIMEOUT);

        let len_lo = u16::from_be_bytes([hdr[0], hdr[1]]) as usize;
        let component = u16::from_be_bytes([hdr[2], hdr[3]]);
        let command = u16::from_be_bytes([hdr[4], hdr[5]]);
        let error = u16::from_be_bytes([hdr[6], hdr[7]]);
        let Some(msg_type) = MsgType::from_wire(hdr[8]) else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid blaze message type",
            ));
        };
        let options = hdr[9];
        let seq = u16::from_be_bytes([hdr[10], hdr[11]]);

        let payload_len = if (options & OPT_JUMBO_FRAME) != 0 {
            let mut hi = [0u8; 2];
            read_exact_continuing(reader, &mut hi, deadline)?;
            let len_hi = u16::from_be_bytes(hi) as usize;
            (len_hi << 16) | len_lo
        } else {
            len_lo
        };

        if payload_len > MAX_FRAME_PAYLOAD {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "blaze frame payload exceeds limit",
            ));
        }

        let mut payload = vec![0u8; payload_len];
        read_exact_continuing(reader, &mut payload, deadline)?;

        Ok(Some(Self {
            component,
            command,
            error,
            msg_type,
            seq,
            payload,
        }))
    }

    /// Writes this frame to a stream and flushes.
    pub fn write_to<W: Write>(&self, writer: &mut W) -> io::Result<()> {
        let bytes = self.encode();
        writer.write_all(&bytes)?;
        writer.flush()
    }
}

fn read_exact_continuing<R: Read>(
    reader: &mut R,
    buf: &mut [u8],
    deadline: Instant,
) -> io::Result<()> {
    let mut read = 0usize;
    while read < buf.len() {
        let Some(tail) = buf.get_mut(read..) else {
            break;
        };
        match reader.read(tail) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated blaze frame payload",
                ));
            }
            Ok(n) => read += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                if Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "timed out mid blaze frame payload",
                    ));
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
                continue;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}
