//! Quazal PRUDP (Packet Reliable UDP) wire codec for V0 (classic & NEX), V1, and Lite.
//!
//! Supports SYN, CONNECT, DATA, DISCONNECT, and PING packets, virtual port (stream
//! type + port) encoding, V0 8-bit and 32-bit checksums, V1 `0xEA 0xD0` framing with
//! header byte `data[11]`, TLV options (0, 1, 2, 3, 4), and HMAC-MD5 signatures,
//! PRUDP Lite framing, payload fragmentation, and standard Quazal RC4 encryption.

/// Maximum accepted PRUDP packet size (guards against hostile allocations).
pub const MAX_PACKET_SIZE: usize = 16_384;

/// Maximum payload bytes placed in a single outbound PRUDP DATA fragment.
pub const MAX_FRAGMENT_PAYLOAD: usize = 1_200;

/// Default Quazal RC4 stream cipher key used on unauthenticated / initial PRUDP streams.
pub const DEFAULT_RC4_KEY: &[u8] = b"CD&ML";

/// PRUDP V1 2-byte magic prefix.
pub const V1_MAGIC: [u8; 2] = [0xEA, 0xD0];

/// PRUDP Lite header magic byte.
pub const LITE_MAGIC: u8 = 0x80;

/// PRUDP SYN packet type.
pub const TYPE_SYN: u8 = 0;
/// PRUDP CONNECT packet type.
pub const TYPE_CONNECT: u8 = 1;
/// PRUDP DATA packet type.
pub const TYPE_DATA: u8 = 2;
/// PRUDP DISCONNECT packet type.
pub const TYPE_DISCONNECT: u8 = 3;
/// PRUDP PING packet type.
pub const TYPE_PING: u8 = 4;

/// PRUDP ACK flag.
pub const FLAG_ACK: u16 = 0x01;
/// PRUDP RELIABLE flag.
pub const FLAG_RELIABLE: u16 = 0x02;
/// PRUDP NEED_ACK flag.
pub const FLAG_NEED_ACK: u16 = 0x04;
/// PRUDP HAS_SIZE flag.
pub const FLAG_HAS_SIZE: u16 = 0x08;
/// PRUDP MULTI_ACK flag (tests).
#[cfg(test)]
pub const FLAG_MULTI_ACK: u16 = 0x200;

/// Quazal Rendez-Vous stream type (tests).
#[cfg(test)]
pub const STREAM_RV: u8 = 2;
/// Quazal Rendez-Vous Secure stream type (tests).
#[cfg(test)]
pub const STREAM_RV_SEC: u8 = 3;
/// Quazal Game stream type (tests).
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
    /// PRUDP Lite: `0x80` magic, compact 11-byte header, no signature or checksum.
    Lite,
}

/// PRUDP virtual port combining a 4-bit stream type and a 4-bit port number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VPort {
    /// 4-bit stream type.
    pub stream_type: u8,
    /// 4-bit port number.
    pub port: u8,
}

impl VPort {
    /// Decodes a virtual port from a single wire byte.
    pub fn from_byte(b: u8) -> Self {
        Self {
            stream_type: (b >> 4) & 0x0F,
            port: b & 0x0F,
        }
    }

    /// Encodes the virtual port into a single wire byte.
    pub fn to_byte(self) -> u8 {
        ((self.stream_type & 0x0F) << 4) | (self.port & 0x0F)
    }
}

/// Parsed PRUDP datagram.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrudpPacket {
    /// PRUDP framing version.
    pub version: PrudpVersion,
    /// Source virtual port.
    pub src: VPort,
    /// Destination virtual port.
    pub dst: VPort,
    /// Packet type (`TYPE_*`).
    pub pkt_type: u8,
    /// Packet flags bitmask (`FLAG_*`).
    pub flags: u16,
    /// Session identifier byte.
    pub session_id: u8,
    /// Multi-ACK version byte (V1).
    pub multi_ack_ver: u8,
    /// Wire packet signature bytes.
    pub signature: Vec<u8>,
    /// Sequence identifier.
    pub seq_id: u16,
    /// Connection signature bytes (SYN/CONNECT).
    pub conn_sig: Vec<u8>,
    /// Fragment identifier (`0` = final or unfragmented).
    pub fragment_id: u8,
    /// Optional V1 TLV option 0 supported functions mask.
    pub supported_functions: Option<u32>,
    /// Optional V1 TLV option 3 initial sequence id.
    pub initial_seq_id: Option<u16>,
    /// Optional V1 TLV option 4 max substream id.
    pub max_substream_id: Option<u8>,
    /// PRUDP Lite substream identifier.
    pub substream_id: u8,
    /// Packet payload bytes.
    pub payload: Vec<u8>,
    /// Wire checksum length detected for V0 Classic packets (1 or 4 bytes).
    pub checksum_len: usize,
}

impl Default for PrudpPacket {
    fn default() -> Self {
        Self {
            version: PrudpVersion::V1,
            src: VPort {
                stream_type: 0,
                port: 0,
            },
            dst: VPort {
                stream_type: 0,
                port: 0,
            },
            pkt_type: TYPE_DATA,
            flags: 0,
            session_id: 0,
            multi_ack_ver: 0,
            signature: Vec::new(),
            seq_id: 0,
            conn_sig: Vec::new(),
            fragment_id: 0,
            supported_functions: None,
            initial_seq_id: None,
            max_substream_id: None,
            substream_id: 0,
            payload: Vec::new(),
            checksum_len: 1,
        }
    }
}

fn read_u16_le(data: &[u8], pos: usize) -> Option<u16> {
    let bytes: [u8; 2] = data.get(pos..pos.checked_add(2)?)?.try_into().ok()?;
    Some(u16::from_le_bytes(bytes))
}

fn read_u32_le(data: &[u8], pos: usize) -> Option<u32> {
    let bytes: [u8; 4] = data.get(pos..pos.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

impl PrudpPacket {
    /// Parses a PRUDP V1, Lite, V0 Classic, or V0 NEX packet from `data`.
    /// Never panics on malformed or truncated input.
    pub fn parse(data: &[u8]) -> Option<Self> {
        Self::parse_with_hints(data, None, None)
    }

    /// Parses a PRUDP packet, preferring `hint` when distinguishing V0 Classic vs V0 NEX.
    #[cfg(test)]
    pub fn parse_with_hint(data: &[u8], hint: Option<PrudpVersion>) -> Option<Self> {
        Self::parse_with_hints(data, hint, None)
    }

    /// Parses a PRUDP packet with optional version and V0 Classic checksum-length hints.
    pub fn parse_with_hints(
        data: &[u8],
        hint: Option<PrudpVersion>,
        v0_csum4: Option<bool>,
    ) -> Option<Self> {
        if data.len() < 11 || data.len() > MAX_PACKET_SIZE {
            return None;
        }
        if data.starts_with(&V1_MAGIC) {
            return Self::parse_v1(data);
        }
        if (hint == Some(PrudpVersion::Lite)
            || (hint.is_none() && data.first() == Some(&LITE_MAGIC)))
            && let Some(pkt) = Self::parse_lite(data)
        {
            return Some(pkt);
        }
        let default_csum = if v0_csum4 == Some(true) { 4 } else { 1 };
        if hint == Some(PrudpVersion::V0Nex) {
            if let Some(pkt) = Self::parse_v0_nex(data) {
                return Some(pkt);
            }
            return Self::parse_v0_classic(data, default_csum);
        }
        if let Some(pkt) = Self::parse_v0_classic(data, default_csum) {
            return Some(pkt);
        }
        Self::parse_v0_nex(data)
    }

    /// Infers the 8-bit V0 checksum base key from a parsed V0 packet with a 1-byte checksum.
    pub fn infer_v0_checksum_key(&self, wire: &[u8]) -> Option<u8> {
        if matches!(self.version, PrudpVersion::V1 | PrudpVersion::Lite) || wire.len() < 11 {
            return None;
        }
        if self.version == PrudpVersion::V0Classic && self.checksum_len != 1 {
            return None;
        }
        let (&last, body) = wire.split_last()?;
        let base0 = checksum_v0_u8(0, body);
        Some(last.wrapping_sub(base0))
    }

    /// Verifies the trailing V0 checksum (1-byte or 4-byte) against `expected_key`.
    pub fn verify_v0_checksum(&self, wire: &[u8], expected_key: u8) -> bool {
        match self.version {
            PrudpVersion::V1 | PrudpVersion::Lite => true,
            PrudpVersion::V0Nex => {
                wire.len() >= 12
                    && wire
                        .split_last()
                        .is_some_and(|(&last, body)| checksum_v0_u8(expected_key, body) == last)
            }
            PrudpVersion::V0Classic => {
                if self.checksum_len == 4 {
                    if wire.len() < 14 {
                        return false;
                    }
                    wire.split_last_chunk::<4>().is_some_and(|(body, &tail)| {
                        checksum_v0_u32(expected_key, body) == u32::from_le_bytes(tail)
                    })
                } else {
                    wire.len() >= 11
                        && wire
                            .split_last()
                            .is_some_and(|(&last, body)| checksum_v0_u8(expected_key, body) == last)
                }
            }
        }
    }

    /// Parses a PRUDP V0 NEX packet explicitly (used by tests and callers that know the variant).
    #[cfg(test)]
    pub fn parse_nex(data: &[u8]) -> Option<Self> {
        if data.len() < 12 || data.len() > MAX_PACKET_SIZE {
            return None;
        }
        Self::parse_v0_nex(data)
    }

    /// Computes the 16-byte PRUDP V1 HMAC-MD5 signature over header fields, options, and payload.
    /// Returns `None` if `self.payload.len()` exceeds `u16::MAX`.
    pub fn compute_v1_signature(
        &self,
        options: &[u8],
        access_key: &[u8],
        session_key: Option<&[u8]>,
    ) -> Option<[u8; 16]> {
        let payload_len = u16::try_from(self.payload.len()).ok()?;
        let key = md5(access_key);
        let mut msg = Vec::with_capacity(
            12 + session_key.map_or(0, |s| s.len()) + options.len() + self.payload.len(),
        );
        // Header bytes [4..14] excluding magic/version/opt_len/signature
        msg.extend_from_slice(&payload_len.to_le_bytes());
        msg.push(self.src.to_byte());
        msg.push(self.dst.to_byte());
        let tf = (self.flags << 4) | ((self.pkt_type & 0x0F) as u16);
        msg.extend_from_slice(&tf.to_le_bytes());
        msg.push(self.session_id);
        msg.push(self.multi_ack_ver);
        msg.extend_from_slice(&self.seq_id.to_le_bytes());
        if let Some(sk) = session_key {
            msg.extend_from_slice(sk);
        }
        msg.extend_from_slice(options);
        msg.extend_from_slice(&self.payload);
        Some(hmac_md5(&key, &msg))
    }

    /// Verifies a PRUDP V1 wire packet's 16-byte HMAC-MD5 signature when `access_key` is known.
    #[cfg(test)]
    pub fn verify_v1_signature(
        &self,
        wire: &[u8],
        access_key: &[u8],
        session_key: Option<&[u8]>,
    ) -> bool {
        if self.version != PrudpVersion::V1 || wire.len() < 30 {
            return false;
        }
        let opt_len = wire[3] as usize;
        let Some(opt_end) = 30usize.checked_add(opt_len) else {
            return false;
        };
        if opt_end > wire.len() {
            return false;
        }
        let Some(expected) = self.compute_v1_signature(&wire[30..opt_end], access_key, session_key)
        else {
            return false;
        };
        constant_time_eq(&expected, &wire[14..30])
    }

    fn parse_v1(data: &[u8]) -> Option<Self> {
        // 2B magic + 12B header + 16B signature = 30B minimum.
        if data.len() < 30 || data.get(2) != Some(&1) {
            return None;
        }
        let option_len = *data.get(3)? as usize;
        let payload_len = read_u16_le(data, 4)? as usize;
        let src = VPort::from_byte(*data.get(6)?);
        let dst = VPort::from_byte(*data.get(7)?);
        let type_flags = read_u16_le(data, 8)?;
        let pkt_type = (type_flags & 0x0F) as u8;
        if pkt_type > TYPE_PING {
            return None;
        }
        let flags = type_flags >> 4;
        let session_id = *data.get(10)?;
        let multi_ack_ver = *data.get(11)?;
        let seq_id = read_u16_le(data, 12)?;
        let signature = data.get(14..30)?.to_vec();

        let opt_end = 30usize.checked_add(option_len)?;
        let payload_end = opt_end.checked_add(payload_len)?;
        let payload = data.get(opt_end..payload_end)?.to_vec();

        // Walk TLV options (id: u8, len: u8, value: [u8; len]).
        let mut supported_functions = None;
        let mut conn_sig = Vec::new();
        let mut fragment_id = 0u8;
        let mut initial_seq_id = None;
        let mut max_substream_id = None;
        let mut pos = 30usize;
        while pos + 2 <= opt_end {
            let opt_id = *data.get(pos)?;
            let opt_sz = *data.get(pos + 1)? as usize;
            pos += 2;
            let next = pos.checked_add(opt_sz)?;
            if next > opt_end {
                break;
            }
            match opt_id {
                0 if opt_sz >= 4 => supported_functions = read_u32_le(data, pos),
                1 => conn_sig = data.get(pos..next)?.to_vec(),
                2 if opt_sz >= 1 => fragment_id = *data.get(pos)?,
                3 if opt_sz >= 2 => initial_seq_id = read_u16_le(data, pos),
                4 if opt_sz >= 1 => max_substream_id = data.get(pos).copied(),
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
            multi_ack_ver,
            signature,
            seq_id,
            conn_sig,
            fragment_id,
            supported_functions,
            initial_seq_id,
            max_substream_id,
            substream_id: 0,
            payload,
            checksum_len: 0,
        })
    }

    fn parse_lite(data: &[u8]) -> Option<Self> {
        // magic(1: 0x80) + flags_type(1) + src(1) + dst(1) + seq(2) + session(1)
        // + substream(1) + fragment(1) + payload_len(2) = 11B header.
        if data.len() < 11 || data.first() != Some(&LITE_MAGIC) {
            return None;
        }
        let tf = *data.get(1)?;
        let pkt_type = tf & 0x0F;
        if pkt_type > TYPE_PING {
            return None;
        }
        let flags = (tf >> 4) as u16;
        let src = VPort::from_byte(*data.get(2)?);
        let dst = VPort::from_byte(*data.get(3)?);
        let seq_id = read_u16_le(data, 4)?;
        let session_id = *data.get(6)?;
        let substream_id = *data.get(7)?;
        let fragment_id = *data.get(8)?;
        let payload_len = read_u16_le(data, 9)? as usize;
        let end = 11usize.checked_add(payload_len)?;
        if end != data.len() {
            return None;
        }
        Some(Self {
            version: PrudpVersion::Lite,
            src,
            dst,
            pkt_type,
            flags,
            session_id,
            multi_ack_ver: 0,
            signature: Vec::new(),
            seq_id,
            conn_sig: Vec::new(),
            fragment_id,
            supported_functions: None,
            initial_seq_id: None,
            max_substream_id: None,
            substream_id,
            payload: data.get(11..end)?.to_vec(),
            checksum_len: 0,
        })
    }

    fn parse_v0_classic(data: &[u8], default_csum_len: usize) -> Option<Self> {
        // Minimum: src(1) + dst(1) + type_flags(1) + session_id(1) + sig(4) + seq(2) + csum(1) = 11.
        if data.len() < 11 {
            return None;
        }
        let src = VPort::from_byte(*data.first()?);
        let dst = VPort::from_byte(*data.get(1)?);
        let tf = *data.get(2)?;
        let pkt_type = tf & 0x07;
        if pkt_type > TYPE_PING {
            return None;
        }
        let flags = (tf >> 3) as u16;
        let session_id = *data.get(3)?;
        let signature = data.get(4..8)?.to_vec();
        let seq_id = read_u16_le(data, 8)?;

        let mut pos = 10usize;
        let mut conn_sig = Vec::new();
        let mut fragment_id = 0u8;

        if pkt_type == TYPE_SYN || pkt_type == TYPE_CONNECT {
            conn_sig = data.get(pos..pos + 4)?.to_vec();
            pos += 4;
        } else if pkt_type == TYPE_DATA {
            fragment_id = *data.get(pos)?;
            pos += 1;
        }

        let (payload, checksum_len) = if (flags & FLAG_HAS_SIZE) != 0 {
            let sz = read_u16_le(data, pos)? as usize;
            pos += 2;
            let end = pos.checked_add(sz)?;
            let rem = data.len().checked_sub(end)?;
            if rem != 1 && rem != 4 {
                return None;
            }
            (data.get(pos..end)?.to_vec(), rem)
        } else if pkt_type == TYPE_SYN || pkt_type == TYPE_PING || pkt_type == TYPE_DISCONNECT {
            let rem = data.len().checked_sub(pos)?;
            if rem != 1 && rem != 4 {
                return None;
            }
            (Vec::new(), rem)
        } else {
            let csum = if default_csum_len == 4 && data.len() >= pos + 4 {
                4
            } else {
                1
            };
            let end = data.len().checked_sub(csum)?;
            (data.get(pos..end)?.to_vec(), csum)
        };

        Some(Self {
            version: PrudpVersion::V0Classic,
            src,
            dst,
            pkt_type,
            flags,
            session_id,
            multi_ack_ver: 0,
            signature,
            seq_id,
            conn_sig,
            fragment_id,
            supported_functions: None,
            initial_seq_id: None,
            max_substream_id: None,
            substream_id: 0,
            payload,
            checksum_len,
        })
    }

    fn parse_v0_nex(data: &[u8]) -> Option<Self> {
        // Minimum: src(1) + dst(1) + type_flags(2) + session_id(1) + sig(4) + seq(2) + csum(1) = 12.
        if data.len() < 12 {
            return None;
        }
        let src = VPort::from_byte(*data.first()?);
        let dst = VPort::from_byte(*data.get(1)?);
        let tf = read_u16_le(data, 2)?;
        let pkt_type = (tf & 0x0F) as u8;
        if pkt_type > TYPE_PING {
            return None;
        }
        let flags = tf >> 4;
        let session_id = *data.get(4)?;
        let signature = data.get(5..9)?.to_vec();
        let seq_id = read_u16_le(data, 9)?;

        let mut pos = 11usize;
        let mut conn_sig = Vec::new();
        let mut fragment_id = 0u8;

        if pkt_type == TYPE_SYN || pkt_type == TYPE_CONNECT {
            conn_sig = data.get(pos..pos + 4)?.to_vec();
            pos += 4;
        } else if pkt_type == TYPE_DATA {
            fragment_id = *data.get(pos)?;
            pos += 1;
        }

        let payload = if (flags & FLAG_HAS_SIZE) != 0 {
            let sz = read_u16_le(data, pos)? as usize;
            pos += 2;
            let end = pos.checked_add(sz)?;
            if end + 1 != data.len() {
                return None;
            }
            data.get(pos..end)?.to_vec()
        } else if pkt_type == TYPE_SYN || pkt_type == TYPE_PING || pkt_type == TYPE_DISCONNECT {
            if pos + 1 != data.len() {
                return None;
            }
            Vec::new()
        } else {
            let end = data.len().checked_sub(1)?;
            if pos >= data.len() {
                return None;
            }
            data.get(pos..end)?.to_vec()
        };

        Some(Self {
            version: PrudpVersion::V0Nex,
            src,
            dst,
            pkt_type,
            flags,
            session_id,
            multi_ack_ver: 0,
            signature,
            seq_id,
            conn_sig,
            fragment_id,
            supported_functions: None,
            initial_seq_id: None,
            max_substream_id: None,
            substream_id: 0,
            payload,
            checksum_len: 1,
        })
    }

    /// Encodes the PRUDP packet into wire bytes.
    #[cfg(test)]
    pub fn encode(&self, checksum_key: u8) -> Vec<u8> {
        self.encode_with_csum_len(checksum_key, self.checksum_len == 4)
    }

    /// Encodes the PRUDP packet, optionally emitting a 4-byte checksum for V0 Classic.
    pub fn encode_with_csum_len(&self, checksum_key: u8, csum4: bool) -> Vec<u8> {
        match self.version {
            PrudpVersion::V1 => self.encode_v1(None, None),
            PrudpVersion::Lite => self.encode_lite(),
            PrudpVersion::V0Classic => self.encode_v0_classic(checksum_key, csum4),
            PrudpVersion::V0Nex => self.encode_v0_nex(checksum_key),
        }
    }

    /// Encodes a PRUDP V1 packet, computing its HMAC-MD5 signature when `access_key` is given.
    pub fn encode_v1(&self, access_key: Option<&[u8]>, session_key: Option<&[u8]>) -> Vec<u8> {
        let Ok(payload_len) = u16::try_from(self.payload.len()) else {
            return Vec::new();
        };
        let mut opts_vec = Vec::with_capacity(34);
        if let Some(sf) = self.supported_functions {
            opts_vec.extend_from_slice(&[0, 4]);
            opts_vec.extend_from_slice(&sf.to_le_bytes());
        }
        if !self.conn_sig.is_empty() {
            let len = self.conn_sig.len().min(16);
            opts_vec.push(1);
            opts_vec.push(len as u8);
            if let Some(prefix) = self.conn_sig.get(..len) {
                opts_vec.extend_from_slice(prefix);
            }
        }
        if self.pkt_type == TYPE_DATA {
            opts_vec.extend_from_slice(&[2, 1, self.fragment_id]);
        }
        if let Some(init_seq) = self.initial_seq_id {
            opts_vec.extend_from_slice(&[3, 2]);
            opts_vec.extend_from_slice(&init_seq.to_le_bytes());
        }
        if let Some(max_sub) = self.max_substream_id {
            opts_vec.extend_from_slice(&[4, 1, max_sub]);
        }
        let opts = opts_vec.as_slice();

        let sig = if let Some(ak) = access_key {
            let Some(sig) = self.compute_v1_signature(opts, ak, session_key) else {
                return Vec::new();
            };
            sig
        } else {
            let mut s = [0u8; 16];
            let copy_len = self.signature.len().min(16);
            if let (Some(dst), Some(src)) = (s.get_mut(..copy_len), self.signature.get(..copy_len))
            {
                dst.copy_from_slice(src);
            }
            s
        };

        let mut out = Vec::with_capacity(30 + opts.len() + self.payload.len());
        out.extend_from_slice(&V1_MAGIC);
        out.push(1u8); // version
        out.push(opts.len() as u8);
        out.extend_from_slice(&payload_len.to_le_bytes());
        out.push(self.src.to_byte());
        out.push(self.dst.to_byte());
        let tf = (self.flags << 4) | ((self.pkt_type & 0x0F) as u16);
        out.extend_from_slice(&tf.to_le_bytes());
        out.push(self.session_id);
        out.push(self.multi_ack_ver);
        out.extend_from_slice(&self.seq_id.to_le_bytes());
        out.extend_from_slice(&sig);
        out.extend_from_slice(opts);
        out.extend_from_slice(&self.payload);
        out
    }

    fn encode_lite(&self) -> Vec<u8> {
        let Ok(payload_len) = u16::try_from(self.payload.len()) else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(11 + self.payload.len());
        out.push(LITE_MAGIC);
        out.push((((self.flags as u8) & 0x0F) << 4) | (self.pkt_type & 0x0F));
        out.push(self.src.to_byte());
        out.push(self.dst.to_byte());
        out.extend_from_slice(&self.seq_id.to_le_bytes());
        out.push(self.session_id);
        out.push(self.substream_id);
        out.push(self.fragment_id);
        out.extend_from_slice(&payload_len.to_le_bytes());
        out.extend_from_slice(&self.payload);
        out
    }

    fn encode_v0_classic(&self, checksum_key: u8, csum4: bool) -> Vec<u8> {
        let mut out = Vec::with_capacity(24 + self.payload.len());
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
        if let (Some(dst), Some(src)) = (sig.get_mut(..copy_len), self.signature.get(..copy_len)) {
            dst.copy_from_slice(src);
        }
        out.extend_from_slice(&sig);
        out.extend_from_slice(&self.seq_id.to_le_bytes());
        if self.pkt_type == TYPE_SYN || self.pkt_type == TYPE_CONNECT {
            let mut cs = [0u8; 4];
            let n = self.conn_sig.len().min(4);
            if let (Some(dst), Some(src)) = (cs.get_mut(..n), self.conn_sig.get(..n)) {
                dst.copy_from_slice(src);
            }
            out.extend_from_slice(&cs);
        } else if self.pkt_type == TYPE_DATA {
            out.push(self.fragment_id);
        }
        if (flags & FLAG_HAS_SIZE) != 0 {
            out.extend_from_slice(&(self.payload.len() as u16).to_le_bytes());
        }
        out.extend_from_slice(&self.payload);
        if csum4 {
            out.extend_from_slice(&checksum_v0_u32(checksum_key, &out).to_le_bytes());
        } else {
            out.push(checksum_v0_u8(checksum_key, &out));
        }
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
        if let (Some(dst), Some(src)) = (sig.get_mut(..copy_len), self.signature.get(..copy_len)) {
            dst.copy_from_slice(src);
        }
        out.extend_from_slice(&sig);
        out.extend_from_slice(&self.seq_id.to_le_bytes());
        if self.pkt_type == TYPE_SYN || self.pkt_type == TYPE_CONNECT {
            let mut cs = [0u8; 4];
            let n = self.conn_sig.len().min(4);
            if let (Some(dst), Some(src)) = (cs.get_mut(..n), self.conn_sig.get(..n)) {
                dst.copy_from_slice(src);
            }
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

/// Splits an outbound PRUDP DATA payload into fragments.
/// Intermediate chunks carry `fragment_id = 1, 2, ...` and the final chunk carries `0`.
pub fn fragment_payload(payload: &[u8], max_chunk: usize) -> Vec<(u8, Vec<u8>)> {
    if max_chunk == 0 || payload.len() <= max_chunk {
        return vec![(0, payload.to_vec())];
    }
    let iter = payload.chunks(max_chunk);
    let last = iter.len().saturating_sub(1);
    let mut out = Vec::with_capacity(iter.len());
    for (i, c) in iter.enumerate() {
        let fid = if i == last {
            0u8
        } else {
            ((i % 254) + 1) as u8
        };
        out.push((fid, c.to_vec()));
    }
    out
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
        multi_ack_ver: req.multi_ack_ver,
        signature: req.signature.clone(),
        seq_id: req.seq_id,
        conn_sig,
        fragment_id: req.fragment_id,
        substream_id: req.substream_id,
        checksum_len: req.checksum_len,
        ..PrudpPacket::default()
    }
}

/// Builds a PRUDP DATA packet replying to a client stream.
pub fn build_data(
    req: &PrudpPacket,
    seq_id: u16,
    fragment_id: u8,
    payload: Vec<u8>,
) -> PrudpPacket {
    PrudpPacket {
        version: req.version,
        src: req.dst,
        dst: req.src,
        pkt_type: TYPE_DATA,
        flags: FLAG_RELIABLE | FLAG_NEED_ACK | FLAG_HAS_SIZE,
        session_id: req.session_id,
        multi_ack_ver: req.multi_ack_ver,
        signature: req.signature.clone(),
        seq_id,
        conn_sig: Vec::new(),
        fragment_id,
        substream_id: req.substream_id,
        payload,
        checksum_len: req.checksum_len,
        ..PrudpPacket::default()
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

/// Quazal PRUDP V0 Classic 32-bit checksum (sum of 32-bit LE words + remaining bytes + base).
pub fn checksum_v0_u32(base: u8, data: &[u8]) -> u32 {
    let mut sum: u32 = base as u32;
    let (chunks, rem) = data.as_chunks::<4>();
    for &c in chunks {
        sum = sum.wrapping_add(u32::from_le_bytes(c));
    }
    let mut tail = [0u8; 4];
    for (dst, &b) in tail.iter_mut().zip(rem.iter()) {
        *dst = b;
    }
    sum.wrapping_add(u32::from_le_bytes(tail))
}

#[cfg(test)]
use peerparty_protocol::transport::ct_eq as constant_time_eq;

pub use peerparty_core::md5::{hmac_md5, md5};

/// Standard Quazal RC4 stream cipher (used to encrypt/decrypt PRUDP DATA payloads).
#[derive(Clone)]
pub struct Rc4 {
    s: [u8; 256],
    i: u8,
    j: u8,
}

impl Rc4 {
    /// Initializes an RC4 cipher state from `key` (falling back to [`DEFAULT_RC4_KEY`] if empty).
    pub fn new(key: &[u8]) -> Self {
        let mut s = [0u8; 256];
        for (idx, slot) in s.iter_mut().enumerate() {
            *slot = idx as u8;
        }
        let key = if key.is_empty() { DEFAULT_RC4_KEY } else { key };
        let mut j = 0u8;
        for i in 0..256usize {
            let si = s.get(i).copied().unwrap_or(0);
            let ki = key.get(i % key.len()).copied().unwrap_or(0);
            j = j.wrapping_add(si).wrapping_add(ki);
            s.swap(i, j as usize);
        }
        Self { s, i: 0, j: 0 }
    }

    /// XORs `buf` in place with the RC4 keystream.
    pub fn apply(&mut self, buf: &mut [u8]) {
        for b in buf.iter_mut() {
            self.i = self.i.wrapping_add(1);
            let si = self.s.get(self.i as usize).copied().unwrap_or(0);
            self.j = self.j.wrapping_add(si);
            self.s.swap(self.i as usize, self.j as usize);
            let a = self.s.get(self.i as usize).copied().unwrap_or(0);
            let c = self.s.get(self.j as usize).copied().unwrap_or(0);
            let k = self.s.get(a.wrapping_add(c) as usize).copied().unwrap_or(0);
            *b ^= k;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_v1_signature_and_encode_reject_oversized_payload() {
        let pkt = PrudpPacket {
            payload: vec![0u8; usize::from(u16::MAX) + 1],
            ..PrudpPacket::default()
        };
        assert_eq!(pkt.compute_v1_signature(&[], b"key", None), None);
        assert!(pkt.encode_v1(Some(b"key"), None).is_empty());
        assert!(pkt.encode_v1(None, None).is_empty());
        assert!(pkt.encode_lite().is_empty());
    }
}
