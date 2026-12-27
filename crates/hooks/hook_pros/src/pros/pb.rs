//! Zero-dependency Protobuf wire-format encoder/decoder and 5-byte gRPC framing
//! for the PROS / Hydra 5 stand-in.

/// Maximum recursion / nesting depth when skipping or parsing submessages.
const MAX_NESTING: usize = 32;
/// Maximum gRPC frame payload size accepted from a client (4 MiB).
pub const MAX_GRPC_PAYLOAD: usize = 4 * 1024 * 1024;

/// Wire type for Protobuf variable-length integers.
pub const WIRE_VARINT: u32 = 0;
/// Wire type for Protobuf fixed 64-bit values.
pub const WIRE_I64: u32 = 1;
/// Wire type for Protobuf length-delimited values.
pub const WIRE_LEN: u32 = 2;
/// Wire type for Protobuf fixed 32-bit values.
pub const WIRE_I32: u32 = 5;

/// Minimal Protobuf binary writer.
#[derive(Default, Clone)]
pub struct PbWriter {
    buf: Vec<u8>,
}

impl PbWriter {
    /// Creates an empty Protobuf writer.
    pub fn new() -> Self {
        Self { buf: Vec::new() }
    }

    /// Consumes the writer and returns the encoded bytes.
    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    /// Writes a `(field, wire)` tag.
    pub fn write_tag(&mut self, field: u32, wire: u32) {
        self.write_varint(u64::from((field << 3) | (wire & 7)));
    }

    /// Writes an unsigned base-128 varint.
    pub fn write_varint(&mut self, mut v: u64) {
        while v >= 0x80 {
            self.buf.push(((v as u8) & 0x7F) | 0x80);
            v >>= 7;
        }
        self.buf.push(v as u8);
    }

    /// Writes a non-zero `i32` field.
    pub fn write_i32(&mut self, field: u32, v: i32) {
        if v != 0 {
            self.write_tag(field, WIRE_VARINT);
            self.write_varint(i64::from(v) as u64);
        }
    }

    /// Writes a non-zero `i64` field.
    pub fn write_i64(&mut self, field: u32, v: i64) {
        if v != 0 {
            self.write_tag(field, WIRE_VARINT);
            self.write_varint(v as u64);
        }
    }

    /// Writes a `true` boolean field.
    pub fn write_bool(&mut self, field: u32, v: bool) {
        if v {
            self.write_tag(field, WIRE_VARINT);
            self.write_varint(1);
        }
    }

    /// Writes a non-empty length-delimited byte slice field.
    pub fn write_bytes(&mut self, field: u32, data: &[u8]) {
        if !data.is_empty() {
            self.write_bytes_always(field, data);
        }
    }

    /// Writes a length-delimited byte slice field even when empty.
    pub fn write_bytes_always(&mut self, field: u32, data: &[u8]) {
        self.write_tag(field, WIRE_LEN);
        self.write_varint(data.len() as u64);
        self.buf.extend_from_slice(data);
    }

    /// Writes a non-empty UTF-8 string field.
    pub fn write_string(&mut self, field: u32, s: &str) {
        if !s.is_empty() {
            self.write_bytes_always(field, s.as_bytes());
        }
    }

    /// Writes a non-empty embedded message field.
    pub fn write_message(&mut self, field: u32, msg: &[u8]) {
        if !msg.is_empty() {
            self.write_bytes_always(field, msg);
        }
    }

    /// Writes an embedded message field even when empty.
    pub fn write_message_always(&mut self, field: u32, msg: &[u8]) {
        self.write_bytes_always(field, msg);
    }
}

/// Minimal Protobuf binary reader over a byte slice.
pub struct PbReader<'a> {
    buf: &'a [u8],
    pos: usize,
    depth: usize,
}

impl<'a> PbReader<'a> {
    /// Creates a new reader over `buf`.
    pub fn new(buf: &'a [u8]) -> Self {
        Self {
            buf,
            pos: 0,
            depth: 0,
        }
    }

    /// Returns `true` when the cursor has reached the end of the buffer.
    pub fn is_eof(&self) -> bool {
        self.pos >= self.buf.len()
    }

    /// Returns the current byte offset into the buffer.
    pub fn pos(&self) -> usize {
        self.pos
    }

    /// Reads an unsigned base-128 varint.
    pub fn read_varint(&mut self) -> Option<u64> {
        let mut out: u64 = 0;
        let mut shift: u32 = 0;
        while self.pos < self.buf.len() {
            let b = self.buf[self.pos];
            self.pos += 1;
            if shift == 63 && (b & 0x7F) > 1 {
                return None;
            }
            out |= u64::from(b & 0x7F) << shift;
            if (b & 0x80) == 0 {
                return Some(out);
            }
            shift += 7;
            if shift >= 64 {
                return None;
            }
        }
        None
    }

    /// Reads the next `(field_number, wire_type)` tag, or `None` at EOF or malformed tag.
    pub fn next_tag(&mut self) -> Option<(u32, u32)> {
        if self.is_eof() {
            return None;
        }
        let tag = self.read_varint()?;
        if tag > u64::from(u32::MAX) {
            return None;
        }
        let field = (tag >> 3) as u32;
        let wire = (tag & 7) as u32;
        if field == 0 {
            return None;
        }
        Some((field, wire))
    }

    /// Reads a length-delimited byte slice.
    pub fn read_bytes(&mut self) -> Option<&'a [u8]> {
        let len = usize::try_from(self.read_varint()?).ok()?;
        let end = self.pos.checked_add(len)?;
        if end > self.buf.len() {
            return None;
        }
        let slice = &self.buf[self.pos..end];
        self.pos = end;
        Some(slice)
    }

    /// Reads a length-delimited UTF-8 string (lossy).
    pub fn read_string(&mut self) -> Option<String> {
        let b = self.read_bytes()?;
        Some(String::from_utf8_lossy(b).into_owned())
    }

    /// Reads a varint-encoded `i32`.
    pub fn read_i32(&mut self) -> Option<i32> {
        Some(self.read_varint()? as i32)
    }

    /// Reads a varint-encoded boolean.
    #[cfg(test)]
    pub fn read_bool(&mut self) -> Option<bool> {
        Some(self.read_varint()? != 0)
    }

    /// Skips a field value of the given wire type.
    pub fn skip(&mut self, wire: u32) -> Option<()> {
        if self.depth >= MAX_NESTING {
            return None;
        }
        self.depth += 1;
        let res = match wire {
            WIRE_VARINT => self.read_varint().map(|_| ()),
            WIRE_I64 => {
                let end = self.pos.checked_add(8)?;
                if end > self.buf.len() {
                    None
                } else {
                    self.pos = end;
                    Some(())
                }
            }
            WIRE_LEN => self.read_bytes().map(|_| ()),
            WIRE_I32 => {
                let end = self.pos.checked_add(4)?;
                if end > self.buf.len() {
                    None
                } else {
                    self.pos = end;
                    Some(())
                }
            }
            _ => None,
        };
        self.depth -= 1;
        res
    }
}

/// Wraps a serialized Protobuf message in a 5-byte uncompressed gRPC length-prefixed frame:
/// `[0x00, len_be32] + payload`.
pub fn grpc_frame(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + payload.len());
    out.push(0);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

/// Unwraps a 5-byte uncompressed gRPC frame from `raw`.
///
/// If `raw` is empty, returns `Some(&[])`. If `raw` begins with a valid uncompressed gRPC
/// frame header whose length fits within `raw`, returns the inner protobuf slice.
pub fn grpc_unframe(raw: &[u8]) -> Option<&[u8]> {
    if raw.is_empty() {
        return Some(&[]);
    }
    if raw.len() < 5 {
        return None;
    }
    let compressed = raw[0];
    if compressed != 0 {
        return None;
    }
    let len = u32::from_be_bytes([raw[1], raw[2], raw[3], raw[4]]) as usize;
    if len > MAX_GRPC_PAYLOAD || 5 + len > raw.len() {
        return None;
    }
    Some(&raw[5..5 + len])
}

/// Encodes `google.protobuf.Timestamp` (`1: int64 seconds; 2: int32 nanos`).
pub fn encode_timestamp(seconds: i64) -> Vec<u8> {
    let mut w = PbWriter::new();
    w.write_i64(1, seconds);
    w.into_bytes()
}

/// Encodes `google.protobuf.Duration` (`1: int64 seconds; 2: int32 nanos`).
pub fn encode_duration(seconds: i64) -> Vec<u8> {
    let mut w = PbWriter::new();
    w.write_i64(1, seconds);
    w.into_bytes()
}

/// Encodes Hydra `NullableString` (`2: string value` when present).
pub fn encode_nullable_string(val: &str) -> Vec<u8> {
    let mut w = PbWriter::new();
    w.write_string(2, val);
    w.into_bytes()
}

/// Decodes Hydra `NullableString` (`1` or `2` string value; Hydra uses field 2 for `data`).
#[cfg(test)]
pub fn decode_nullable_string(raw: &[u8]) -> Option<String> {
    let mut r = PbReader::new(raw);
    while let Some((f, wire)) = r.next_tag() {
        match (f, wire) {
            (1 | 2, WIRE_LEN) => return r.read_string(),
            _ => r.skip(wire)?,
        }
    }
    None
}

/// Parsed Hydra `ServiceVersion` (`1: major; 2: minor; 3: hash`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServiceVersion {
    /// Major version number.
    pub major: i32,
    /// Minor version number.
    pub minor: i32,
    /// Build or commit hash string.
    pub hash: String,
}

impl ServiceVersion {
    /// Decodes a `ServiceVersion` from raw protobuf bytes.
    pub fn decode(raw: &[u8]) -> Self {
        let mut out = Self::default();
        let mut r = PbReader::new(raw);
        while let Some((f, wire)) = r.next_tag() {
            match (f, wire) {
                (1, WIRE_VARINT) => {
                    if let Some(v) = r.read_i32() {
                        out.major = v;
                    }
                }
                (2, WIRE_VARINT) => {
                    if let Some(v) = r.read_i32() {
                        out.minor = v;
                    }
                }
                (3, WIRE_LEN) => {
                    if let Some(s) = r.read_string() {
                        out.hash = s;
                    }
                }
                _ => {
                    if r.skip(wire).is_none() {
                        break;
                    }
                }
            }
        }
        out
    }

    /// Encodes this `ServiceVersion` to raw protobuf bytes.
    pub fn encode(&self) -> Vec<u8> {
        let mut w = PbWriter::new();
        w.write_i32(1, self.major);
        w.write_i32(2, self.minor);
        w.write_string(3, &self.hash);
        w.into_bytes()
    }
}

/// Parsed Hydra `ServiceIdentity` (`1: name; 2: ServiceVersion`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServiceIdentity {
    /// Service name string.
    pub name: String,
    /// Service version metadata.
    pub version: ServiceVersion,
}

impl ServiceIdentity {
    /// Decodes a `ServiceIdentity` from raw protobuf bytes.
    pub fn decode(raw: &[u8]) -> Self {
        let mut out = Self::default();
        let mut r = PbReader::new(raw);
        while let Some((f, wire)) = r.next_tag() {
            match (f, wire) {
                (1, WIRE_LEN) => {
                    if let Some(s) = r.read_string() {
                        out.name = s;
                    }
                }
                (2, WIRE_LEN) => {
                    if let Some(b) = r.read_bytes() {
                        out.version = ServiceVersion::decode(b);
                    }
                }
                _ => {
                    if r.skip(wire).is_none() {
                        break;
                    }
                }
            }
        }
        out
    }

    /// Encodes this `ServiceIdentity` to raw protobuf bytes.
    pub fn encode(&self) -> Vec<u8> {
        let mut w = PbWriter::new();
        w.write_string(1, &self.name);
        let v = self.version.encode();
        w.write_message_always(2, &v);
        w.into_bytes()
    }
}

/// Encodes Hydra `EndpointInfo` (`1: ServiceIdentity; 2: ip; 3: port; 4: scheme`).
/// `scheme`: `0` = SECURED (HTTPS/WSS), `1` = UNSECURED, `2` = UDP.
pub fn encode_endpoint_info(
    service: &ServiceIdentity,
    host: &str,
    port: i32,
    scheme: i32,
) -> Vec<u8> {
    let mut w = PbWriter::new();
    let svc = service.encode();
    w.write_message_always(1, &svc);
    w.write_string(2, host);
    w.write_i32(3, port);
    if scheme != 0 {
        w.write_i32(4, scheme);
    }
    w.into_bytes()
}

/// Extracts `title_id` from a `TitleIdentity` message (`1: title_id; 2: title_secret`).
pub fn decode_title_id(raw: &[u8]) -> Option<String> {
    let mut r = PbReader::new(raw);
    while let Some((f, wire)) = r.next_tag() {
        match (f, wire) {
            (1, WIRE_LEN) => return r.read_string(),
            _ => r.skip(wire)?,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_primitives_and_grpc_framing() {
        let mut w = PbWriter::new();
        w.write_string(1, "hello");
        w.write_i32(2, 42);
        w.write_i64(3, 1_700_000_000);
        w.write_bool(4, true);
        let bytes = w.into_bytes();

        let framed = grpc_frame(&bytes);
        assert_eq!(framed[0], 0);
        assert_eq!(grpc_unframe(&framed), Some(bytes.as_slice()));

        let mut r = PbReader::new(&bytes);
        assert_eq!(r.next_tag(), Some((1, WIRE_LEN)));
        assert_eq!(r.read_string().as_deref(), Some("hello"));
        assert_eq!(r.next_tag(), Some((2, WIRE_VARINT)));
        assert_eq!(r.read_i32(), Some(42));
        assert_eq!(r.next_tag(), Some((3, WIRE_VARINT)));
        assert_eq!(r.read_varint(), Some(1_700_000_000));
        assert_eq!(r.next_tag(), Some((4, WIRE_VARINT)));
        assert_eq!(r.read_bool(), Some(true));
        assert!(r.is_eof());
    }

    #[test]
    fn rejects_invalid_or_compressed_grpc_frames() {
        assert_eq!(grpc_unframe(&[]), Some(&[][..]));
        assert_eq!(grpc_unframe(&[0, 0, 0]), None);
        assert_eq!(grpc_unframe(&[1, 0, 0, 0, 1, 0xAA]), None);
        assert_eq!(grpc_unframe(&[0, 0, 0, 0, 10, 1, 2]), None);
    }

    #[test]
    fn round_trips_service_identity() {
        let orig = ServiceIdentity {
            name: "Authorization".to_string(),
            version: ServiceVersion {
                major: 5,
                minor: 1,
                hash: "abc123".to_string(),
            },
        };
        let encoded = orig.encode();
        assert_eq!(ServiceIdentity::decode(&encoded), orig);
    }

    #[test]
    fn round_trips_negative_varints_and_rejects_u32_overflow_tags() {
        let mut w = PbWriter::new();
        w.write_i32(1, -1);
        w.write_i64(2, -42);
        let bytes = w.into_bytes();
        let mut r = PbReader::new(&bytes);
        assert_eq!(r.next_tag(), Some((1, WIRE_VARINT)));
        assert_eq!(r.read_i32(), Some(-1));
        assert_eq!(r.next_tag(), Some((2, WIRE_VARINT)));
        assert_eq!(r.read_varint().map(|v| v as i64), Some(-42));
        assert!(r.is_eof());

        let mut bad = PbWriter::new();
        bad.write_varint((1u64 << 35) | u64::from(WIRE_VARINT));
        let bad_bytes = bad.into_bytes();
        let mut br = PbReader::new(&bad_bytes);
        assert_eq!(br.next_tag(), None);
    }

    #[test]
    fn rejects_varint_tenth_byte_overflow() {
        // Maximum valid u64: 9 bytes of 0xFF followed by 0x01.
        let max_valid = [0xFFu8, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x01];
        let mut r = PbReader::new(&max_valid);
        assert_eq!(r.read_varint(), Some(u64::MAX));
        assert!(r.is_eof());

        // 10th byte with value 0x02 overflows u64.
        let overflow = [0xFFu8, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x02];
        let mut r_bad = PbReader::new(&overflow);
        assert_eq!(r_bad.read_varint(), None);
    }
}
