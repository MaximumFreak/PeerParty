//! Quazal PRUDP (Packet Reliable UDP) wire codec for V0 (classic & NEX) and V1.
//!
//! Supports SYN, CONNECT, DATA, DISCONNECT, and PING packets, virtual port (stream
//! type + port) encoding, V0 8-bit checksums, V1 `0xEA 0xD0` framing, and standard
//! Quazal RC4 payload encryption.

/// Maximum accepted PRUDP packet size (guards against hostile allocations).
pub const MAX_PACKET_SIZE: usize = 16_384;

/// Default Quazal RC4 stream cipher key used on unauthenticated / initial PRUDP streams.
pub const DEFAULT_RC4_KEY: &[u8] = b"CD&ML";

/// PRUDP V1 2-byte magic prefix.
pub const V1_MAGIC: [u8; 2] = [0xEA, 0xD0];

/// PRUDP packet types.
pub const TYPE_SYN: u8 = 0;
pub const TYPE_CONNECT: u8 = 1;
pub const TYPE_DATA: u8 = 2;
pub const TYPE_DISCONNECT: u8 = 3;
pub const TYPE_PING: u8 = 4;

/// PRUDP packet flags.
pub const FLAG_ACK: u16 = 0x01;
pub const FLAG_RELIABLE: u16 = 0x02;
pub const FLAG_NEED_ACK: u16 = 0x04;
pub const FLAG_HAS_SIZE: u16 = 0x08;
#[cfg(test)]
pub const FLAG_MULTI_ACK: u16 = 0x200;

/// Quazal PRUDP stream types (upper 4 bits of virtual port byte).
#[cfg(test)]
pub const STREAM_RV: u8 = 2;
#[cfg(test)]
pub const STREAM_RV_SEC: u8 = 3;
#[cfg(test)]
pub const STREAM_GAME: u8 = 10;

/// PRUDP protocol framing variant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrudpVersion {
    /// Classic V0: 1-byte `(flags << 3) | type`, 4-byte signature, 1-byte or 4-byte checksum.
    V0Classic,
    /// Extended V0 (NEX): 2-byte LE `(flags << 4) | type`, 4-byte signature, 1-byte checksum.
    V0Nex,
    /// V1: `0xEA 0xD0` magic, 12-byte header, 16-byte signature, TLV options, payload.
    V1,
}

/// PRUDP virtual port combining a 4-bit stream type and a 4-bit port number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VPort {
    pub stream_type: u8,
    pub port: u8,
}

impl VPort {
    pub fn from_byte(b: u8) -> Self {
        Self {
            stream_type: (b >> 4) & 0x0F,
            port: b & 0x0F,
        }
    }

    pub fn to_byte(self) -> u8 {
        ((self.stream_type & 0x0F) << 4) | (self.port & 0x0F)
    }
}

/// Parsed PRUDP datagram.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrudpPacket {
    pub version: PrudpVersion,
    pub src: VPort,
    pub dst: VPort,
    pub pkt_type: u8,
    pub flags: u16,
    pub session_id: u8,
    pub signature: Vec<u8>,
    pub seq_id: u16,
    pub conn_sig: Vec<u8>,
    pub fragment_id: u8,
    pub payload: Vec<u8>,
}

impl PrudpPacket {
    /// Parses a PRUDP V1, V0 Classic, or V0 NEX packet from `data`.
    /// Never panics on malformed or truncated input.
    #[cfg(test)]
    pub fn parse(data: &[u8]) -> Option<Self> {
        Self::parse_with_hint(data, None)
    }

    /// Parses a PRUDP packet, preferring `hint` when distinguishing V0 Classic vs V0 NEX.
    pub fn parse_with_hint(data: &[u8], hint: Option<PrudpVersion>) -> Option<Self> {
        if data.len() < 11 || data.len() > MAX_PACKET_SIZE {
            return None;
        }
        if data[0] == V1_MAGIC[0] && data[1] == V1_MAGIC[1] {
            return Self::parse_v1(data);
        }
        if hint == Some(PrudpVersion::V0Nex) {
            if let Some(pkt) = Self::parse_v0_nex(data) {
                return Some(pkt);
            }
            return Self::parse_v0_classic(data);
        }
        if let Some(pkt) = Self::parse_v0_classic(data) {
            return Some(pkt);
        }
        Self::parse_v0_nex(data)
    }

    /// Infers the 8-bit V0 checksum base key from a parsed V0 packet with a 1-byte checksum.
    pub fn infer_v0_checksum_key(&self, wire: &[u8]) -> Option<u8> {
        if self.version == PrudpVersion::V1 || wire.len() < 11 {
            return None;
        }
        if self.version == PrudpVersion::V0Classic {
            let hdr_len = 10usize
                + match self.pkt_type {
                    TYPE_SYN | TYPE_CONNECT => 4,
                    TYPE_DATA => 1,
                    _ => 0,
                }
                + if (self.flags & FLAG_HAS_SIZE) != 0 {
                    2
                } else {
                    0
                };
            // Skip 4-byte checksum V0 Classic packets.
            if hdr_len + self.payload.len() + 1 != wire.len() {
                return None;
            }
        }
        let base0 = checksum_v0_u8(0, &wire[..wire.len() - 1]);
        Some(wire[wire.len() - 1].wrapping_sub(base0))
    }

    /// Parses a PRUDP V0 NEX packet explicitly (used by tests and callers that know the variant).
    #[cfg(test)]
    pub fn parse_nex(data: &[u8]) -> Option<Self> {
        if data.len() < 12 || data.len() > MAX_PACKET_SIZE {
            return None;
        }
        Self::parse_v0_nex(data)
    }

    fn parse_v1(data: &[u8]) -> Option<Self> {
        // 2B magic + 12B header + 16B signature = 30B minimum.
        if data.len() < 30 {
            return None;
        }
        if data[2] != 1 {
            return None;
        }
        let option_len = data[3] as usize;
        let payload_len = u16::from_le_bytes([data[4], data[5]]) as usize;
        let src = VPort::from_byte(data[6]);
        let dst = VPort::from_byte(data[7]);
        let type_flags = u16::from_le_bytes([data[8], data[9]]);
        let pkt_type = (type_flags & 0x0F) as u8;
        if pkt_type > TYPE_PING {
            return None;
        }
        let flags = type_flags >> 4;
        let session_id = data[10];
        let seq_id = u16::from_le_bytes([data[12], data[13]]);
        let signature = data[14..30].to_vec();

        let opt_end = 30usize.checked_add(option_len)?;
        let payload_end = opt_end.checked_add(payload_len)?;
        if payload_end > data.len() {
            return None;
        }

        // Walk TLV options (id: u8, len: u8, value: [u8; len]).
        let mut conn_sig = Vec::new();
        let mut fragment_id = 0u8;
        let mut pos = 30usize;
        while pos + 2 <= opt_end {
            let opt_id = data[pos];
            let opt_sz = data[pos + 1] as usize;
            pos += 2;
            let next = pos.checked_add(opt_sz)?;
            if next > opt_end {
                break;
            }
            match opt_id {
                1 => conn_sig = data[pos..next].to_vec(),
                2 if opt_sz >= 1 => fragment_id = data[pos],
                _ => {}
            }
            pos = next;
        }

        Some(Self {
            version: PrudpVersion::V1,
            src,
            dst,
            pkt_type,
            flags,
            session_id,
            signature,
            seq_id,
            conn_sig,
            fragment_id,
            payload: data[opt_end..payload_end].to_vec(),
        })
    }

    fn parse_v0_classic(data: &[u8]) -> Option<Self> {
        // Minimum: src(1) + dst(1) + type_flags(1) + session_id(1) + sig(4) + seq(2) + csum(1) = 11.
        if data.len() < 11 {
            return None;
        }
        let src = VPort::from_byte(data[0]);
        let dst = VPort::from_byte(data[1]);
        let tf = data[2];
        let pkt_type = tf & 0x07;
        if pkt_type > TYPE_PING {
            return None;
        }
        let flags = (tf >> 3) as u16;
        let session_id = data[3];
        let signature = data[4..8].to_vec();
        let seq_id = u16::from_le_bytes([data[8], data[9]]);

        let mut pos = 10usize;
        let mut conn_sig = Vec::new();
        let mut fragment_id = 0u8;

        if pkt_type == TYPE_SYN || pkt_type == TYPE_CONNECT {
            if pos + 4 > data.len() {
                return None;
            }
            conn_sig = data[pos..pos + 4].to_vec();
            pos += 4;
        } else if pkt_type == TYPE_DATA {
            if pos + 1 > data.len() {
                return None;
            }
            fragment_id = data[pos];
            pos += 1;
        }

        let payload = if (flags & FLAG_HAS_SIZE) != 0 {
            if pos + 2 > data.len() {
                return None;
            }
            let sz = u16::from_le_bytes([data[pos], data[pos + 1]]) as usize;
            pos += 2;
            let end = pos.checked_add(sz)?;
            // Remaining bytes must be 1-byte or 4-byte checksum.
            if end + 1 != data.len() && end + 4 != data.len() {
                return None;
            }
            data[pos..end].to_vec()
        } else if pkt_type == TYPE_SYN || pkt_type == TYPE_PING || pkt_type == TYPE_DISCONNECT {
            if pos + 1 != data.len() && pos + 4 != data.len() {
                return None;
            }
            Vec::new()
        } else {
            if pos >= data.len() {
                return None;
            }
            data[pos..data.len() - 1].to_vec()
        };

        Some(Self {
            version: PrudpVersion::V0Classic,
            src,
            dst,
            pkt_type,
            flags,
            session_id,
            signature,
            seq_id,
            conn_sig,
            fragment_id,
            payload,
        })
    }

    fn parse_v0_nex(data: &[u8]) -> Option<Self> {
        // Minimum: src(1) + dst(1) + type_flags(2) + session_id(1) + sig(4) + seq(2) + csum(1) = 12.
        if data.len() < 12 {
            return None;
        }
        let src = VPort::from_byte(data[0]);
        let dst = VPort::from_byte(data[1]);
        let tf = u16::from_le_bytes([data[2], data[3]]);
        let pkt_type = (tf & 0x0F) as u8;
        if pkt_type > TYPE_PING {
            return None;
        }
        let flags = tf >> 4;
        let session_id = data[4];
        let signature = data[5..9].to_vec();
        let seq_id = u16::from_le_bytes([data[9], data[10]]);

        let mut pos = 11usize;
        let mut conn_sig = Vec::new();
        let mut fragment_id = 0u8;

        if pkt_type == TYPE_SYN || pkt_type == TYPE_CONNECT {
            if pos + 4 > data.len() {
                return None;
            }
            conn_sig = data[pos..pos + 4].to_vec();
            pos += 4;
        } else if pkt_type == TYPE_DATA {
            if pos + 1 > data.len() {
                return None;
            }
            fragment_id = data[pos];
            pos += 1;
        }

        let payload = if (flags & FLAG_HAS_SIZE) != 0 {
            if pos + 2 > data.len() {
                return None;
            }
            let sz = u16::from_le_bytes([data[pos], data[pos + 1]]) as usize;
            pos += 2;
            let end = pos.checked_add(sz)?;
            if end + 1 != data.len() {
                return None;
            }
            data[pos..end].to_vec()
        } else if pkt_type == TYPE_SYN || pkt_type == TYPE_PING || pkt_type == TYPE_DISCONNECT {
            if pos + 1 != data.len() {
                return None;
            }
            Vec::new()
        } else {
            if pos >= data.len() {
                return None;
            }
            data[pos..data.len() - 1].to_vec()
        };

        Some(Self {
            version: PrudpVersion::V0Nex,
            src,
            dst,
            pkt_type,
            flags,
            session_id,
            signature,
            seq_id,
            conn_sig,
            fragment_id,
            payload,
        })
    }

    /// Encodes the PRUDP packet into wire bytes.
    pub fn encode(&self, checksum_key: u8) -> Vec<u8> {
        match self.version {
            PrudpVersion::V1 => self.encode_v1(),
            PrudpVersion::V0Classic => self.encode_v0_classic(checksum_key),
            PrudpVersion::V0Nex => self.encode_v0_nex(checksum_key),
        }
    }

    fn encode_v1(&self) -> Vec<u8> {
        let mut opts = Vec::new();
        if !self.conn_sig.is_empty() {
            let len = self.conn_sig.len().min(16);
            opts.push(1u8);
            opts.push(len as u8);
            opts.extend_from_slice(&self.conn_sig[..len]);
        }
        if self.pkt_type == TYPE_DATA {
            opts.push(2u8);
            opts.push(1u8);
            opts.push(self.fragment_id);
        }

        let mut out = Vec::with_capacity(30 + opts.len() + self.payload.len());
        out.extend_from_slice(&V1_MAGIC);
        out.push(1u8); // version
        out.push(opts.len() as u8);
        out.extend_from_slice(&(self.payload.len() as u16).to_le_bytes());
        out.push(self.src.to_byte());
        out.push(self.dst.to_byte());
        let tf = (self.flags << 4) | ((self.pkt_type & 0x0F) as u16);
        out.extend_from_slice(&tf.to_le_bytes());
        out.push(self.session_id);
        out.push(0u8); // reserved / multi-ack version
        out.extend_from_slice(&self.seq_id.to_le_bytes());
        let mut sig = [0u8; 16];
        let copy_len = self.signature.len().min(16);
        sig[..copy_len].copy_from_slice(&self.signature[..copy_len]);
        out.extend_from_slice(&sig);
        out.extend_from_slice(&opts);
        out.extend_from_slice(&self.payload);
        out
    }

    fn encode_v0_classic(&self, checksum_key: u8) -> Vec<u8> {
        let mut out = Vec::with_capacity(20 + self.payload.len());
        out.push(self.src.to_byte());
        out.push(self.dst.to_byte());
        let flags = if self.payload.is_empty() {
            self.flags & !FLAG_HAS_SIZE
        } else {
            self.flags | FLAG_HAS_SIZE
        };
        let tf = (((flags as u8) & 0x1F) << 3) | (self.pkt_type & 0x07);
        out.push(tf);
        out.push(self.session_id);
        let mut sig = [0u8; 4];
        let copy_len = self.signature.len().min(4);
        sig[..copy_len].copy_from_slice(&self.signature[..copy_len]);
        out.extend_from_slice(&sig);
        out.extend_from_slice(&self.seq_id.to_le_bytes());
        if self.pkt_type == TYPE_SYN || self.pkt_type == TYPE_CONNECT {
            let mut cs = [0u8; 4];
            let n = self.conn_sig.len().min(4);
            cs[..n].copy_from_slice(&self.conn_sig[..n]);
            out.extend_from_slice(&cs);
        } else if self.pkt_type == TYPE_DATA {
            out.push(self.fragment_id);
        }
        if (flags & FLAG_HAS_SIZE) != 0 {
            out.extend_from_slice(&(self.payload.len() as u16).to_le_bytes());
        }
        out.extend_from_slice(&self.payload);
        out.push(checksum_v0_u8(checksum_key, &out));
        out
    }

    fn encode_v0_nex(&self, checksum_key: u8) -> Vec<u8> {
        let mut out = Vec::with_capacity(21 + self.payload.len());
        out.push(self.src.to_byte());
        out.push(self.dst.to_byte());
        let flags = if self.payload.is_empty() {
            self.flags & !FLAG_HAS_SIZE
        } else {
            self.flags | FLAG_HAS_SIZE
        };
        let tf = (flags << 4) | ((self.pkt_type & 0x0F) as u16);
        out.extend_from_slice(&tf.to_le_bytes());
        out.push(self.session_id);
        let mut sig = [0u8; 4];
        let copy_len = self.signature.len().min(4);
        sig[..copy_len].copy_from_slice(&self.signature[..copy_len]);
        out.extend_from_slice(&sig);
        out.extend_from_slice(&self.seq_id.to_le_bytes());
        if self.pkt_type == TYPE_SYN || self.pkt_type == TYPE_CONNECT {
            let mut cs = [0u8; 4];
            let n = self.conn_sig.len().min(4);
            cs[..n].copy_from_slice(&self.conn_sig[..n]);
            out.extend_from_slice(&cs);
        } else if self.pkt_type == TYPE_DATA {
            out.push(self.fragment_id);
        }
        if (flags & FLAG_HAS_SIZE) != 0 {
            out.extend_from_slice(&(self.payload.len() as u16).to_le_bytes());
        }
        out.extend_from_slice(&self.payload);
        out.push(checksum_v0_u8(checksum_key, &out));
        out
    }
}

/// Builds a PRUDP ACK packet replying to `req`.
pub fn build_ack(req: &PrudpPacket, conn_sig: Vec<u8>) -> PrudpPacket {
    PrudpPacket {
        version: req.version,
        src: req.dst,
        dst: req.src,
        pkt_type: req.pkt_type,
        flags: FLAG_ACK,
        session_id: req.session_id,
        signature: req.signature.clone(),
        seq_id: req.seq_id,
        conn_sig,
        fragment_id: req.fragment_id,
        payload: Vec::new(),
    }
}

/// Builds a PRUDP DATA packet replying to a client stream.
pub fn build_data(req: &PrudpPacket, seq_id: u16, payload: Vec<u8>) -> PrudpPacket {
    PrudpPacket {
        version: req.version,
        src: req.dst,
        dst: req.src,
        pkt_type: TYPE_DATA,
        flags: FLAG_RELIABLE | FLAG_NEED_ACK | FLAG_HAS_SIZE,
        session_id: req.session_id,
        signature: req.signature.clone(),
        seq_id,
        conn_sig: Vec::new(),
        fragment_id: 0,
        payload,
    }
}

/// Standard Quazal PRUDP V0 8-bit checksum (sum of 32-bit LE words folded + base key).
pub fn checksum_v0_u8(base: u8, data: &[u8]) -> u8 {
    let mut sum: u32 = 0;
    let (chunks, rem) = data.as_chunks::<4>();
    for &c in chunks {
        sum = sum.wrapping_add(u32::from_le_bytes(c));
    }
    let mut total: u8 = base;
    for b in sum.to_le_bytes() {
        total = total.wrapping_add(b);
    }
    for &b in rem {
        total = total.wrapping_add(b);
    }
    total
}

/// Standard Quazal RC4 stream cipher (used to encrypt/decrypt PRUDP DATA payloads).
#[derive(Clone)]
pub struct Rc4 {
    s: [u8; 256],
    i: u8,
    j: u8,
}

impl Rc4 {
    pub fn new(key: &[u8]) -> Self {
        let mut s = [0u8; 256];
        for (idx, slot) in s.iter_mut().enumerate() {
            *slot = idx as u8;
        }
        let key = if key.is_empty() { DEFAULT_RC4_KEY } else { key };
        let mut j = 0u8;
        for i in 0..256usize {
            j = j.wrapping_add(s[i]).wrapping_add(key[i % key.len()]);
            s.swap(i, j as usize);
        }
        Self { s, i: 0, j: 0 }
    }

    pub fn apply(&mut self, buf: &mut [u8]) {
        for b in buf.iter_mut() {
            self.i = self.i.wrapping_add(1);
            self.j = self.j.wrapping_add(self.s[self.i as usize]);
            self.s.swap(self.i as usize, self.j as usize);
            let k = self.s[self.s[self.i as usize].wrapping_add(self.s[self.j as usize]) as usize];
            *b ^= k;
        }
    }
}
