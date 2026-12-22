//! Tend/Brisk wire framing types and OOB codecs for the coherence 2.x Replication Server.

/// TCP transport magic code sent by `TcpTransportLoop` before `room_uid`.
pub const TCP_MAGIC_CODE: u16 = 1337;
/// Maximum Replication Server packet size (`Brisk.MaxMTU = ushort.MaxValue / 2`).
pub const MAX_RS_PACKET: usize = 32_767;
/// Default negotiated MTU returned in `ConnectResponse`.
pub const DEFAULT_MTU: u16 = 1200;
/// Default send frequency (Hz) returned in `ConnectResponse`.
pub const DEFAULT_SEND_FREQ: u8 = 20;
/// Maximum protocol version constants matching `Coherence.ProtocolDef.Version`.
const VER_CONNECT_MTU: u32 = 2;
const VER_CONNECTION_VALIDATION: u32 = 5;
const VER_HOST_PAYLOAD: u32 = 7;

/// Brisk mode byte immediately following `TendHeader`.
pub const BRISK_MODE_NORMAL: u8 = 0x01;
pub const BRISK_MODE_OOB: u8 = 0x02;

/// Brisk out-of-band message type IDs (`Coherence.Brisk.Models.OobMessageType`).
pub const OOB_CHANGE_SEND_FREQ: u8 = 1;
pub const OOB_KEEP_ALIVE: u8 = 2;
pub const OOB_KICK_REQUEST: u8 = 4;
pub const OOB_VALIDATE_REQ: u8 = 5;
pub const OOB_VALIDATE_RESP: u8 = 6;
pub const OOB_CONNECT_REQ: u8 = 7;
pub const OOB_CONNECT_RESP: u8 = 8;
pub const OOB_DISCONNECT_REQ: u8 = 9;
pub const OOB_ACK: u8 = 11;
pub const OOB_SHUTDOWN_NOTICE: u8 = 12;

/// Decoded `Coherence.Tend.TendHeader`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TendHeader {
    pub is_reliable: bool,
    pub packet_id: u16,
    pub received_id: u16,
    pub receive_mask: u32,
}

impl TendHeader {
    /// Serializes a `TendHeader` using MSB-first bit packing matching `OutBitStream`.
    pub fn encode(&self, out: &mut Vec<u8>) {
        if !self.is_reliable {
            out.push(0x00);
            return;
        }
        let pid = u64::from(self.packet_id & 0x07FF);
        let rid = u64::from(self.received_id & 0x07FF);
        let mask = u64::from(self.receive_mask);
        // 55 bits MSB-first packed into top 55 bits of a 56-bit (7-byte) big-endian value:
        // bit 55: isReliable (1)
        // bits 44..54: packetID (11 bits)
        // bits 33..43: receivedID (11 bits)
        // bits 1..32: receiveMask (32 bits)
        // bit 0: 0 padding
        let packed: u64 = (1u64 << 55) | (pid << 44) | (rid << 33) | (mask << 1);
        let be = packed.to_be_bytes();
        out.extend_from_slice(&be[1..8]);
    }

    /// Deserializes a `TendHeader`, returning `(header, bytes_consumed)`.
    pub fn decode(data: &[u8]) -> Option<(Self, usize)> {
        let first = *data.first()?;
        let is_reliable = (first & 0x80) != 0;
        if !is_reliable {
            return Some((
                Self {
                    is_reliable: false,
                    packet_id: 0,
                    received_id: 0,
                    receive_mask: 0,
                },
                1,
            ));
        }
        if data.len() < 7 {
            return None;
        }
        let mut buf = [0u8; 8];
        buf[1..8].copy_from_slice(&data[..7]);
        let packed = u64::from_be_bytes(buf);
        let packet_id = ((packed >> 44) & 0x07FF) as u16;
        let received_id = ((packed >> 33) & 0x07FF) as u16;
        let receive_mask = ((packed >> 1) & 0xFFFF_FFFF) as u32;
        Some((
            Self {
                is_reliable: true,
                packet_id,
                received_id,
                receive_mask,
            },
            7,
        ))
    }
}

/// Parsed fields from `Coherence.Brisk.Models.ConnectInfo`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectInfo {
    pub protocol_version: u32,
    pub room_uid: u64,
    pub schema_id: String,
    pub auth_token: String,
    pub room_secret: String,
    pub is_simulator: bool,
    pub scene: u32,
    pub rs_version: String,
    pub mtu: u16,
}

fn read_u8(buf: &[u8], off: &mut usize) -> Option<u8> {
    let b = *buf.get(*off)?;
    *off += 1;
    Some(b)
}

fn read_u16_le(buf: &[u8], off: &mut usize) -> Option<u16> {
    let slice = buf.get(*off..*off + 2)?;
    *off += 2;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(buf: &[u8], off: &mut usize) -> Option<u32> {
    let slice = buf.get(*off..*off + 4)?;
    *off += 4;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_u64_le(buf: &[u8], off: &mut usize) -> Option<u64> {
    let slice = buf.get(*off..*off + 8)?;
    *off += 8;
    Some(u64::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}

fn read_byte_rle_str(buf: &[u8], off: &mut usize) -> Option<String> {
    let len = usize::from(read_u8(buf, off)?);
    let slice = buf.get(*off..*off + len)?;
    *off += len;
    Some(String::from_utf8_lossy(slice).into_owned())
}

fn read_short_rle_str(buf: &[u8], off: &mut usize) -> Option<String> {
    let len = usize::from(read_u16_le(buf, off)?);
    let slice = buf.get(*off..*off + len)?;
    *off += len;
    Some(String::from_utf8_lossy(slice).into_owned())
}

/// Parses a `ConnectInfo` payload immediately after `OOB_CONNECT_REQ`.
pub fn parse_connect_info(payload: &[u8]) -> Option<ConnectInfo> {
    let mut off = 0usize;
    let protocol_version = read_u32_le(payload, &mut off)?;
    let room_uid = read_u64_le(payload, &mut off)?;
    let schema_id = read_byte_rle_str(payload, &mut off)?;
    let auth_token = read_short_rle_str(payload, &mut off)?;
    let room_secret = read_byte_rle_str(payload, &mut off)?;
    let is_simulator = read_u8(payload, &mut off)? != 0;
    let scene = read_u32_le(payload, &mut off)?;
    let rs_version = read_byte_rle_str(payload, &mut off)?;
    let mtu = if protocol_version >= VER_CONNECT_MTU && off + 2 <= payload.len() {
        read_u16_le(payload, &mut off)?.clamp(256, MAX_RS_PACKET as u16)
    } else {
        DEFAULT_MTU
    };
    if protocol_version >= VER_CONNECTION_VALIDATION && off + 2 <= payload.len() {
        let custom_len = usize::from(read_u16_le(payload, &mut off)?);
        let _ = payload.get(off..off.saturating_add(custom_len));
    }
    Some(ConnectInfo {
        protocol_version,
        room_uid,
        schema_id,
        auth_token,
        room_secret,
        is_simulator,
        scene,
        rs_version,
        mtu,
    })
}

/// Encodes a Brisk OOB `ConnectResponse` packet (with unreliable `TendHeader`).
pub fn encode_connect_response(
    client_id: u32,
    send_freq: u8,
    sim_frame: u64,
    mtu: u16,
    protocol_version: u32,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(32);
    TendHeader {
        is_reliable: false,
        packet_id: 0,
        received_id: 0,
        receive_mask: 0,
    }
    .encode(&mut out);
    out.push(BRISK_MODE_OOB);
    out.push(OOB_CONNECT_RESP);
    out.extend_from_slice(&client_id.to_le_bytes());
    out.push(send_freq);
    out.extend_from_slice(&sim_frame.to_le_bytes());
    if protocol_version >= VER_CONNECT_MTU {
        out.extend_from_slice(&mtu.to_le_bytes());
    }
    if protocol_version >= VER_HOST_PAYLOAD {
        out.extend_from_slice(&0u16.to_le_bytes()); // empty CustomPayload
    }
    out
}

/// Encodes a Brisk OOB `Ack` packet (unreliable or reliable).
pub fn encode_oob_ack(tend: TendHeader) -> Vec<u8> {
    let mut out = Vec::with_capacity(10);
    tend.encode(&mut out);
    out.push(BRISK_MODE_OOB);
    out.push(OOB_ACK);
    out
}

/// Encodes a Brisk OOB `KeepAlive` packet.
pub fn encode_oob_keep_alive() -> Vec<u8> {
    let mut out = Vec::with_capacity(4);
    TendHeader {
        is_reliable: false,
        packet_id: 0,
        received_id: 0,
        receive_mask: 0,
    }
    .encode(&mut out);
    out.push(BRISK_MODE_OOB);
    out.push(OOB_KEEP_ALIVE);
    out
}
