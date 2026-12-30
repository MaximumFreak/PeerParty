//! Quazal RMC (Remote Method Call) and DDL (Data Definition Language) wire codec.
//!
//! Framing:
//! - `size: u32 LE` (byte length of the body that follows)
//! - Request: `protocol_id | 0x80` (`u8`; `0x7F` followed by `u16 LE` for extended IDs),
//!   `call_id: u32 LE`, `method_id: u32 LE`, `params: [u8]`
//! - Response: `protocol_id` (`u8` or `0x7F` + `u16 LE`), `success: u8`:
//!   - `1`: `call_id: u32 LE`, `method_id | 0x8000: u32 LE`, `result: [u8]`
//!   - `0`: `error_code: u32 LE`, `call_id: u32 LE`

/// Maximum accepted RMC payload size.
pub const MAX_RMC_SIZE: usize = 65_536;
/// Maximum DDL string length (including trailing NUL).
pub const MAX_DDL_STRING: usize = 4_096;
/// Maximum DDL buffer length.
pub const MAX_DDL_BUFFER: usize = 32_768;
/// Maximum DDL list item count.
pub const MAX_DDL_LIST: usize = 256;

/// Standard Quazal RMC success result code.
pub const RESULT_OK: u32 = 0x0001_0001;
/// Quazal RMC unimplemented method error code.
pub const ERR_UNIMPLEMENTED: u32 = 0x8001_0002;
/// Quazal RMC missing data error code.
pub const ERR_MISSING_DATA: u32 = 0x8001_0009;

/// Decoded Quazal RMC request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RmcRequest {
    /// Target RMC protocol identifier.
    pub protocol_id: u16,
    /// Caller-assigned request identifier echoed in the response.
    pub call_id: u32,
    /// Invoked method identifier.
    pub method_id: u32,
    /// Serialized DDL parameter bytes.
    pub params: Vec<u8>,
}

/// Decoded Quazal RMC response.
#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RmcResponse {
    /// Successful RMC response carrying serialized method output.
    Ok {
        /// Target protocol identifier.
        protocol_id: u16,
        /// Caller-assigned request identifier echoed from the request.
        call_id: u32,
        /// Invoked method identifier.
        method_id: u32,
        /// Serialized DDL return payload bytes.
        result: Vec<u8>,
    },
    /// Error RMC response carrying a protocol error code.
    Err {
        /// Target protocol identifier.
        protocol_id: u16,
        /// Caller-assigned request identifier echoed from the request.
        call_id: u32,
        /// Protocol-specific error code.
        error_code: u32,
    },
}

fn read_u16_le(data: &[u8], pos: usize) -> Option<u16> {
    let bytes: [u8; 2] = data.get(pos..pos.checked_add(2)?)?.try_into().ok()?;
    Some(u16::from_le_bytes(bytes))
}

fn read_u32_le(data: &[u8], pos: usize) -> Option<u32> {
    let bytes: [u8; 4] = data.get(pos..pos.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

fn read_u64_le(data: &[u8], pos: usize) -> Option<u64> {
    let bytes: [u8; 8] = data.get(pos..pos.checked_add(8)?)?.try_into().ok()?;
    Some(u64::from_le_bytes(bytes))
}

/// Parses a single Quazal RMC request and returns the number of bytes consumed.
fn parse_rmc_request_one(data: &[u8]) -> Option<(RmcRequest, usize)> {
    if data.len() < 13 || data.len() > MAX_RMC_SIZE + 4 {
        return None;
    }
    let declared_size = read_u32_le(data, 0)? as usize;
    if declared_size == 0 || declared_size > MAX_RMC_SIZE {
        return None;
    }
    let body_end = 4usize.checked_add(declared_size)?;
    let body = data.get(4..body_end)?;
    let first = *body.first()?;
    if (first & 0x80) == 0 {
        return None;
    }
    let raw_proto = first & 0x7F;
    let (protocol_id, mut pos) = if raw_proto == 0x7F {
        (read_u16_le(body, 1)?, 3usize)
    } else {
        (raw_proto as u16, 1usize)
    };
    let call_id = read_u32_le(body, pos)?;
    pos += 4;
    let method_id = read_u32_le(body, pos)?;
    pos += 4;
    Some((
        RmcRequest {
            protocol_id,
            call_id,
            method_id,
            params: body.get(pos..)?.to_vec(),
        },
        body_end,
    ))
}

/// Parses a Quazal RMC request from `data`. Never panics on malformed bytes.
pub fn parse_rmc_request(data: &[u8]) -> Option<RmcRequest> {
    parse_rmc_request_one(data).map(|(req, _)| req)
}

/// Parses all concatenated Quazal RMC requests from `data` (bounded to avoid amplification).
pub fn parse_rmc_requests(data: &[u8]) -> Vec<RmcRequest> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    const MAX_BATCH: usize = 32;
    while let Some(rest) = data.get(pos..)
        && !rest.is_empty()
        && out.len() < MAX_BATCH
    {
        let Some((req, consumed)) = parse_rmc_request_one(rest) else {
            break;
        };
        out.push(req);
        pos += consumed;
    }
    out
}

/// Encodes a Quazal RMC request.
pub fn encode_rmc_request(
    protocol_id: u16,
    call_id: u32,
    method_id: u32,
    params: &[u8],
) -> Vec<u8> {
    let proto_len = if protocol_id < 0x7F { 1 } else { 3 };
    let body_len = proto_len + 8 + params.len();
    let mut out = Vec::with_capacity(4 + body_len);
    out.extend_from_slice(&(body_len as u32).to_le_bytes());
    if protocol_id < 0x7F {
        out.push((protocol_id as u8) | 0x80);
    } else {
        out.push(0xFF);
        out.extend_from_slice(&protocol_id.to_le_bytes());
    }
    out.extend_from_slice(&call_id.to_le_bytes());
    out.extend_from_slice(&method_id.to_le_bytes());
    out.extend_from_slice(params);
    out
}

/// Encodes a Quazal RMC success response.
pub fn encode_rmc_success(
    protocol_id: u16,
    call_id: u32,
    method_id: u32,
    result: &[u8],
) -> Vec<u8> {
    let proto_len = if protocol_id < 0x7F { 1 } else { 3 };
    let body_len = proto_len + 9 + result.len();
    let mut out = Vec::with_capacity(4 + body_len);
    out.extend_from_slice(&(body_len as u32).to_le_bytes());
    if protocol_id < 0x7F {
        out.push(protocol_id as u8);
    } else {
        out.push(0x7F);
        out.extend_from_slice(&protocol_id.to_le_bytes());
    }
    out.push(1u8); // success
    out.extend_from_slice(&call_id.to_le_bytes());
    out.extend_from_slice(&(method_id | 0x8000).to_le_bytes());
    out.extend_from_slice(result);
    out
}

/// Encodes a Quazal RMC error response.
pub fn encode_rmc_error(protocol_id: u16, call_id: u32, error_code: u32) -> Vec<u8> {
    let proto_len = if protocol_id < 0x7F { 1 } else { 3 };
    let body_len = proto_len + 9;
    let mut out = Vec::with_capacity(4 + body_len);
    out.extend_from_slice(&(body_len as u32).to_le_bytes());
    if protocol_id < 0x7F {
        out.push(protocol_id as u8);
    } else {
        out.push(0x7F);
        out.extend_from_slice(&protocol_id.to_le_bytes());
    }
    out.push(0u8); // error
    out.extend_from_slice(&error_code.to_le_bytes());
    out.extend_from_slice(&call_id.to_le_bytes());
    out
}

/// Parses a Quazal RMC response from `data`. Never panics on malformed bytes.
#[cfg(test)]
pub fn parse_rmc_response(data: &[u8]) -> Option<RmcResponse> {
    if data.len() < 14 || data.len() > MAX_RMC_SIZE + 4 {
        return None;
    }
    let declared_size = u32::from_le_bytes([data[0], data[1], data[2], data[3]]) as usize;
    if declared_size == 0 || declared_size > MAX_RMC_SIZE {
        return None;
    }
    let body_end = 4usize.checked_add(declared_size)?;
    if body_end > data.len() {
        return None;
    }
    let body = &data[4..body_end];
    let first = *body.first()?;
    let (protocol_id, mut pos) = if first == 0x7F {
        if body.len() < 3 {
            return None;
        }
        (u16::from_le_bytes([body[1], body[2]]), 3usize)
    } else {
        (first as u16, 1usize)
    };
    let success = *body.get(pos)?;
    pos += 1;
    if pos + 8 > body.len() {
        return None;
    }
    if success == 1 {
        let call_id = u32::from_le_bytes([body[pos], body[pos + 1], body[pos + 2], body[pos + 3]]);
        pos += 4;
        let method_id =
            u32::from_le_bytes([body[pos], body[pos + 1], body[pos + 2], body[pos + 3]]) & !0x8000;
        pos += 4;
        Some(RmcResponse::Ok {
            protocol_id,
            call_id,
            method_id,
            result: body[pos..].to_vec(),
        })
    } else if success == 0 {
        let error_code =
            u32::from_le_bytes([body[pos], body[pos + 1], body[pos + 2], body[pos + 3]]);
        pos += 4;
        let call_id = u32::from_le_bytes([body[pos], body[pos + 1], body[pos + 2], body[pos + 3]]);
        Some(RmcResponse::Err {
            protocol_id,
            call_id,
            error_code,
        })
    } else {
        None
    }
}

/// Bounds-checked reader for Quazal DDL primitives.
pub struct DdlReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> DdlReader<'a> {
    /// Creates a new reader starting at offset 0 of `buf`.
    pub fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    /// Reads a single `u8` value.
    #[cfg(test)]
    pub fn read_u8(&mut self) -> Option<u8> {
        let b = *self.buf.get(self.pos)?;
        self.pos += 1;
        Some(b)
    }

    /// Reads a single boolean byte.
    #[cfg(test)]
    pub fn read_bool(&mut self) -> Option<bool> {
        self.read_u8().map(|b| b != 0)
    }

    /// Reads a little-endian `u16`.
    pub fn read_u16(&mut self) -> Option<u16> {
        let v = read_u16_le(self.buf, self.pos)?;
        self.pos += 2;
        Some(v)
    }

    /// Reads a little-endian `u32`.
    pub fn read_u32(&mut self) -> Option<u32> {
        let v = read_u32_le(self.buf, self.pos)?;
        self.pos += 4;
        Some(v)
    }

    /// Reads a little-endian `u64`.
    pub fn read_u64(&mut self) -> Option<u64> {
        let v = read_u64_le(self.buf, self.pos)?;
        self.pos += 8;
        Some(v)
    }

    /// Reads a `u16 LE` length-prefixed NUL-terminated DDL string.
    pub fn read_string(&mut self) -> Option<String> {
        let len = self.read_u16()? as usize;
        if len == 0 {
            return Some(String::new());
        }
        if len > MAX_DDL_STRING {
            return None;
        }
        let slice = self.buf.get(self.pos..self.pos + len)?;
        self.pos += len;
        let trimmed = slice.strip_suffix(&[0]).unwrap_or(slice);
        Some(String::from_utf8_lossy(trimmed).into_owned())
    }

    /// Reads a `u32 LE` length-prefixed byte buffer.
    pub fn read_buffer(&mut self) -> Option<Vec<u8>> {
        let len = self.read_u32()? as usize;
        if len > MAX_DDL_BUFFER {
            return None;
        }
        let slice = self.buf.get(self.pos..self.pos + len)?;
        self.pos += len;
        Some(slice.to_vec())
    }

    /// Reads a bounded `u32 LE` DDL list element count.
    pub fn read_list_len(&mut self) -> Option<usize> {
        let n = self.read_u32()? as usize;
        if n > MAX_DDL_LIST {
            return None;
        }
        Some(n)
    }
}

/// Builder for Quazal DDL payloads.
#[derive(Default)]
pub struct DdlWriter {
    buf: Vec<u8>,
}

impl DdlWriter {
    /// Creates an empty DDL writer.
    pub fn new() -> Self {
        Self { buf: Vec::new() }
    }

    /// Appends a single boolean byte.
    pub fn write_bool(&mut self, v: bool) {
        self.buf.push(u8::from(v));
    }

    /// Appends a little-endian `u16`.
    pub fn write_u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    /// Appends a little-endian `u32`.
    pub fn write_u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    /// Appends a little-endian `u64`.
    pub fn write_u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    /// Writes a DDL NUL-terminated string prefixed by its `u16 LE` length (including `\0`),
    /// truncating safely on a UTF-8 char boundary.
    pub fn write_string(&mut self, s: &str) {
        let max_bytes = MAX_DDL_STRING.saturating_sub(1);
        let mut take = s.len().min(max_bytes);
        while take > 0 && !s.is_char_boundary(take) {
            take -= 1;
        }
        let wire_len = (take + 1) as u16;
        self.write_u16(wire_len);
        if let Some(prefix) = s.as_bytes().get(..take) {
            self.buf.extend_from_slice(prefix);
        }
        self.buf.push(0u8);
    }

    /// Writes a `u32 LE` length-prefixed byte buffer.
    pub fn write_buffer(&mut self, data: &[u8]) {
        let take = data.len().min(MAX_DDL_BUFFER);
        self.write_u32(take as u32);
        if let Some(prefix) = data.get(..take) {
            self.buf.extend_from_slice(prefix);
        }
    }

    /// Consumes the writer and returns the encoded DDL bytes.
    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }
}
