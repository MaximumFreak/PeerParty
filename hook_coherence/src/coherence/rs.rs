//! Local LAN Replication Server (Brisk + Tend over UDP & TCP) and 1-byte Ping echo
//! server for the coherence 2.x stand-in.
//!
//! Wire framing matches `Coherence.Tend` (MSB-first bit-packed `TendHeader`: 1 byte
//! unreliable `0x00`, or 7 bytes reliable with 11-bit sequence IDs and 32-bit receive
//! mask), `Coherence.Brisk` (`0x01 = NormalMode`, `0x02 = OobMode`, little-endian OOB
//! messages), and `Coherence.Transport.TcpTransportLoop` (`MAGIC_CODE = 1337` u16 LE,
//! 8-byte `room_uid` u64 LE, followed by 2-byte LE length-prefixed frames).

use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream, UdpSocket};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use peerparty_core::PeerId;
use peerparty_core::sync::traced::Mutex;

use crate::sys::lock_order::{LockLevel, lock_ordered};

use super::RS_SOCK;

/// TCP transport magic code sent by `TcpTransportLoop` before `room_uid`.
pub const TCP_MAGIC_CODE: u16 = 1337;
/// Maximum Replication Server packet size (`Brisk.MaxMTU = ushort.MaxValue / 2`).
pub const MAX_RS_PACKET: usize = 32_767;
/// Maximum number of local RS client sessions tracked simultaneously.
const MAX_RS_CLIENTS: usize = 128;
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

#[derive(Clone)]
enum ClientSink {
    Udp(SocketAddr),
    Tcp(Sender<Vec<u8>>),
}

struct RsClient {
    room_uid: u64,
    send_freq: u8,
    next_out_seq: u16,
    last_in_seq: u16,
    in_mask: u32,
    has_in_seq: bool,
    last_seen: Instant,
    sink: ClientSink,
}

impl RsClient {
    fn record_incoming_reliable(&mut self, seq: u16) {
        let seq = seq & 0x07FF;
        if !self.has_in_seq {
            self.has_in_seq = true;
            self.last_in_seq = seq;
            self.in_mask = 0;
            return;
        }
        let diff = seq.wrapping_sub(self.last_in_seq) & 0x07FF;
        if diff == 0 {
            return;
        }
        if diff < 1024 {
            // Newer sequence
            let shift = u32::from(diff);
            self.in_mask = if shift > 32 {
                0
            } else if shift == 32 {
                1u32 << 31
            } else {
                (self.in_mask << shift) | (1u32 << (shift - 1))
            };
            self.last_in_seq = seq;
        } else {
            // Older out-of-order sequence
            let age = (2048 - diff) as u32;
            if (1..=32).contains(&age) {
                self.in_mask |= 1u32 << (age - 1);
            }
        }
    }

    fn next_reliable_header(&mut self) -> TendHeader {
        let seq = self.next_out_seq & 0x07FF;
        self.next_out_seq = (self.next_out_seq + 1) & 0x07FF;
        TendHeader {
            is_reliable: true,
            packet_id: seq,
            received_id: self.last_in_seq,
            receive_mask: self.in_mask,
        }
    }
}

#[derive(Default)]
struct RsState {
    clients: HashMap<u32, RsClient>,
    udp_by_addr: HashMap<SocketAddr, u32>,
    udp_socket: Option<UdpSocket>,
}

fn rs_state() -> &'static Mutex<RsState> {
    static STATE: OnceLock<Mutex<RsState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("coherence.rs", RsState::default()))
}

fn next_client_id() -> u32 {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn current_sim_frame() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    let elapsed = START.get_or_init(Instant::now).elapsed().as_millis() as u64;
    // 20 Hz simulation tick counter
    (elapsed / 50).max(1)
}

fn send_to_sink(udp_sock: Option<&UdpSocket>, sink: &ClientSink, bytes: &[u8]) {
    match sink {
        ClientSink::Udp(addr) => {
            if let Some(sock) = udp_sock {
                let _ = sock.send_to(bytes, addr);
            }
        }
        ClientSink::Tcp(tx) => {
            let _ = tx.send(bytes.to_vec());
        }
    }
}

/// Processes one incoming Brisk/Tend packet from either UDP or TCP.
fn handle_rs_packet(
    raw: &[u8],
    sink: ClientSink,
    existing_client_id: Option<u32>,
    fallback_room_uid: u64,
) -> Option<u32> {
    if raw.len() < 2 || raw.len() > MAX_RS_PACKET {
        return existing_client_id;
    }
    let (tend, tend_len) = TendHeader::decode(raw)?;
    let rest = raw.get(tend_len..)?;
    let mode = *rest.first()?;
    let body = rest.get(1..)?;

    if mode == BRISK_MODE_OOB {
        let oob_type = *body.first()?;
        let oob_payload = body.get(1..)?;
        return handle_oob(
            tend,
            oob_type,
            oob_payload,
            sink,
            existing_client_id,
            fallback_room_uid,
        );
    }

    if mode == BRISK_MODE_NORMAL {
        handle_normal_mode(tend, body, existing_client_id);
    }
    existing_client_id
}

fn handle_oob(
    tend: TendHeader,
    oob_type: u8,
    payload: &[u8],
    sink: ClientSink,
    existing_client_id: Option<u32>,
    fallback_room_uid: u64,
) -> Option<u32> {
    match oob_type {
        OOB_CONNECT_REQ => {
            let info = parse_connect_info(payload).unwrap_or(ConnectInfo {
                protocol_version: 12,
                room_uid: fallback_room_uid,
                schema_id: String::new(),
                auth_token: String::new(),
                room_secret: String::new(),
                is_simulator: false,
                scene: 0,
                rs_version: String::new(),
                mtu: DEFAULT_MTU,
            });
            let room_uid = if info.room_uid != 0 {
                info.room_uid
            } else {
                fallback_room_uid
            };
            let cid = existing_client_id.unwrap_or_else(next_client_id);
            let resp = encode_connect_response(
                cid,
                DEFAULT_SEND_FREQ,
                current_sim_frame(),
                info.mtu,
                info.protocol_version,
            );
            let mut st = lock_ordered(rs_state(), LockLevel::SdkState, "coherence.rs");
            if st.clients.len() >= MAX_RS_CLIENTS
                && !st.clients.contains_key(&cid)
                && let Some(oldest) = st
                    .clients
                    .iter()
                    .min_by_key(|(_, c)| c.last_seen)
                    .map(|(k, _)| *k)
                && let Some(removed) = st.clients.remove(&oldest)
                && let ClientSink::Udp(a) = removed.sink
            {
                st.udp_by_addr.remove(&a);
            }
            if let ClientSink::Udp(addr) = sink {
                st.udp_by_addr.insert(addr, cid);
            }
            st.clients.insert(
                cid,
                RsClient {
                    room_uid,
                    send_freq: DEFAULT_SEND_FREQ,
                    next_out_seq: 1,
                    last_in_seq: 0,
                    in_mask: 0,
                    has_in_seq: false,
                    last_seen: Instant::now(),
                    sink: sink.clone(),
                },
            );
            send_to_sink(st.udp_socket.as_ref(), &sink, &resp);
            Some(cid)
        }
        OOB_KEEP_ALIVE => {
            let mut st = lock_ordered(rs_state(), LockLevel::SdkState, "coherence.rs");
            let ack_hdr = if let Some(cid) = existing_client_id
                && let Some(c) = st.clients.get_mut(&cid)
            {
                c.last_seen = Instant::now();
                if tend.is_reliable {
                    c.record_incoming_reliable(tend.packet_id);
                    c.next_reliable_header()
                } else {
                    TendHeader {
                        is_reliable: false,
                        packet_id: 0,
                        received_id: 0,
                        receive_mask: 0,
                    }
                }
            } else {
                TendHeader {
                    is_reliable: false,
                    packet_id: 0,
                    received_id: 0,
                    receive_mask: 0,
                }
            };
            let ack = encode_oob_ack(ack_hdr);
            let ka = encode_oob_keep_alive();
            send_to_sink(st.udp_socket.as_ref(), &sink, &ack);
            send_to_sink(st.udp_socket.as_ref(), &sink, &ka);
            existing_client_id
        }
        OOB_ACK => {
            if let Some(cid) = existing_client_id {
                let mut st = lock_ordered(rs_state(), LockLevel::SdkState, "coherence.rs");
                if let Some(c) = st.clients.get_mut(&cid) {
                    c.last_seen = Instant::now();
                }
            }
            existing_client_id
        }
        OOB_CHANGE_SEND_FREQ => {
            let mut st = lock_ordered(rs_state(), LockLevel::SdkState, "coherence.rs");
            let ack_hdr = if let Some(cid) = existing_client_id
                && let Some(c) = st.clients.get_mut(&cid)
            {
                if let Some(&freq) = payload.first()
                    && freq > 0
                {
                    c.send_freq = freq;
                }
                c.last_seen = Instant::now();
                if tend.is_reliable {
                    c.record_incoming_reliable(tend.packet_id);
                    c.next_reliable_header()
                } else {
                    TendHeader {
                        is_reliable: false,
                        packet_id: 0,
                        received_id: 0,
                        receive_mask: 0,
                    }
                }
            } else {
                TendHeader {
                    is_reliable: false,
                    packet_id: 0,
                    received_id: 0,
                    receive_mask: 0,
                }
            };
            let ack = encode_oob_ack(ack_hdr);
            send_to_sink(st.udp_socket.as_ref(), &sink, &ack);
            existing_client_id
        }
        OOB_DISCONNECT_REQ => {
            if let Some(cid) = existing_client_id {
                let mut st = lock_ordered(rs_state(), LockLevel::SdkState, "coherence.rs");
                if let Some(removed) = st.clients.remove(&cid)
                    && let ClientSink::Udp(a) = removed.sink
                {
                    st.udp_by_addr.remove(&a);
                }
            }
            None
        }
        OOB_KICK_REQUEST => {
            if let Some(sender_cid) = existing_client_id
                && payload.len() >= 4
            {
                let target_cid =
                    u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
                let mut st = lock_ordered(rs_state(), LockLevel::SdkState, "coherence.rs");
                let same_room = st
                    .clients
                    .get(&sender_cid)
                    .zip(st.clients.get(&target_cid))
                    .is_some_and(|(s, t)| s.room_uid == t.room_uid);
                if same_room
                    && let Some(removed) = st.clients.remove(&target_cid)
                    && let ClientSink::Udp(a) = removed.sink
                {
                    st.udp_by_addr.remove(&a);
                }
            }
            existing_client_id
        }
        OOB_VALIDATE_REQ | OOB_VALIDATE_RESP | OOB_SHUTDOWN_NOTICE => existing_client_id,
        _ => existing_client_id,
    }
}

fn handle_normal_mode(tend: TendHeader, normal_payload: &[u8], sender_cid: Option<u32>) {
    let Some(cid) = sender_cid else {
        return;
    };

    let (room_uid, local_targets) = {
        let mut st = lock_ordered(rs_state(), LockLevel::SdkState, "coherence.rs");
        let Some(sender) = st.clients.get_mut(&cid) else {
            return;
        };
        sender.last_seen = Instant::now();
        let room_uid = sender.room_uid;
        let sender_sink = sender.sink.clone();
        let ack_hdr = if tend.is_reliable {
            sender.record_incoming_reliable(tend.packet_id);
            Some(sender.next_reliable_header())
        } else {
            None
        };
        if let Some(hdr) = ack_hdr {
            let ack = encode_oob_ack(hdr);
            send_to_sink(st.udp_socket.as_ref(), &sender_sink, &ack);
        }

        // Collect all other local clients in the same room (split-screen / multi-instance).
        let mut targets: Vec<(ClientSink, Vec<u8>)> = Vec::new();
        let peer_cids: Vec<u32> = st
            .clients
            .iter()
            .filter(|(k, c)| **k != cid && c.room_uid == room_uid)
            .map(|(k, _)| *k)
            .collect();
        for other_cid in peer_cids {
            if let Some(other) = st.clients.get_mut(&other_cid) {
                let hdr = if tend.is_reliable {
                    other.next_reliable_header()
                } else {
                    TendHeader {
                        is_reliable: false,
                        packet_id: 0,
                        received_id: 0,
                        receive_mask: 0,
                    }
                };
                let mut pkt = Vec::with_capacity(8 + normal_payload.len());
                hdr.encode(&mut pkt);
                pkt.push(BRISK_MODE_NORMAL);
                pkt.extend_from_slice(normal_payload);
                targets.push((other.sink.clone(), pkt));
            }
        }
        for (target_sink, pkt) in &targets {
            send_to_sink(st.udp_socket.as_ref(), target_sink, pkt);
        }
        (room_uid, targets.len())
    };
    let _ = local_targets;

    // Relay across PeerParty LAN P2P channel to remote peers.
    if let Some(lan) = crate::net::lan_if_started() {
        let mut wire = Vec::with_capacity(13 + normal_payload.len());
        wire.extend_from_slice(&room_uid.to_le_bytes());
        wire.extend_from_slice(&cid.to_le_bytes());
        wire.push(u8::from(tend.is_reliable));
        wire.extend_from_slice(normal_payload);
        let me = lan.me();
        for (peer, _) in lan.peers() {
            if peer != me {
                let _ = lan.send(
                    peer,
                    RS_SOCK,
                    0,
                    &wire,
                    tend.is_reliable,
                    tend.is_reliable,
                    true,
                );
            }
        }
    }
}

/// Ingests a relayed Replication Server NormalMode packet from a remote PeerParty LAN peer.
pub fn ingest_lan_rs_packet(_from: PeerId, data: &[u8]) {
    if data.len() < 14 || data.len() > MAX_RS_PACKET + 13 {
        return;
    }
    let room_uid = u64::from_le_bytes([
        data[0], data[1], data[2], data[3], data[4], data[5], data[6], data[7],
    ]);
    let is_reliable = data[12] != 0;
    let payload = &data[13..];

    let mut st = lock_ordered(rs_state(), LockLevel::SdkState, "coherence.rs");
    let matching: Vec<u32> = st
        .clients
        .iter()
        .filter(|(_, c)| c.room_uid == room_uid)
        .map(|(k, _)| *k)
        .collect();
    let mut outbound: Vec<(ClientSink, Vec<u8>)> = Vec::new();
    for cid in matching {
        if let Some(c) = st.clients.get_mut(&cid) {
            let hdr = if is_reliable {
                c.next_reliable_header()
            } else {
                TendHeader {
                    is_reliable: false,
                    packet_id: 0,
                    received_id: 0,
                    receive_mask: 0,
                }
            };
            let mut pkt = Vec::with_capacity(8 + payload.len());
            hdr.encode(&mut pkt);
            pkt.push(BRISK_MODE_NORMAL);
            pkt.extend_from_slice(payload);
            outbound.push((c.sink.clone(), pkt));
        }
    }
    for (sink, pkt) in &outbound {
        send_to_sink(st.udp_socket.as_ref(), sink, pkt);
    }
}

/// Number of local clients currently connected to `room_uid`.
pub fn connected_players_for_room(room_uid: u64) -> usize {
    let st = lock_ordered(rs_state(), LockLevel::SdkState, "coherence.rs");
    st.clients
        .values()
        .filter(|c| c.room_uid == room_uid)
        .count()
}

fn spawn_ping_servers() -> (String, u16) {
    let udp = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).ok();
    let port = udp
        .as_ref()
        .and_then(|s| s.local_addr().ok())
        .map(|a| a.port())
        .unwrap_or(0);

    if let Some(sock) = udp {
        if port != 0 {
            peerparty_core::own::udp(port).forever();
        }
        let _ = std::thread::Builder::new()
            .name("peerparty-coh-ping-udp".into())
            .spawn(move || {
                let mut buf = [0u8; 64];
                while let Ok((n, from)) = sock.recv_from(&mut buf) {
                    if n >= 1 {
                        let _ = sock.send_to(&buf[..n], from);
                    }
                }
            });
    }

    // Bind TCP ping echo on the same port if available (PingClient supports UDP and TCP).
    if port != 0
        && let Ok(listener) = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))
    {
        peerparty_core::own::tcp(port).forever();
        let _ = std::thread::Builder::new()
            .name("peerparty-coh-ping-tcp".into())
            .spawn(move || {
                for stream in listener.incoming().flatten() {
                    let _ = std::thread::Builder::new()
                        .name("peerparty-coh-ping-conn".into())
                        .spawn(move || {
                            let mut s = stream;
                            let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
                            let mut b = [0u8; 16];
                            if let Ok(n) = s.read(&mut b)
                                && n > 0
                            {
                                let _ = s.write_all(&b[..n]);
                                let _ = s.flush();
                            }
                        });
                }
            });
    }

    ("127.0.0.1".to_string(), port)
}

/// Returns `(ip, port)` of the local 1-byte coherence Ping echo server, starting it once.
pub fn ping_endpoint() -> (String, u16) {
    static PING: OnceLock<(String, u16)> = OnceLock::new();
    PING.get_or_init(spawn_ping_servers).clone()
}

fn drain_tcp_outgoing(stream: &mut TcpStream, rx: &Receiver<Vec<u8>>) -> bool {
    loop {
        match rx.try_recv() {
            Ok(pkt) => {
                if pkt.len() <= MAX_RS_PACKET {
                    let len_le = (pkt.len() as u16).to_le_bytes();
                    if stream.write_all(&len_le).is_err()
                        || stream.write_all(&pkt).is_err()
                        || stream.flush().is_err()
                    {
                        return false;
                    }
                }
            }
            Err(TryRecvError::Empty) => return true,
            Err(TryRecvError::Disconnected) => return false,
        }
    }
}

fn serve_tcp_rs_client(mut stream: TcpStream) {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(25)));

    // First 10 bytes from `TcpTransportLoop`: MAGIC_CODE (1337u16 LE) + room_uid (u64 LE).
    let mut handshake = [0u8; 10];
    let mut read_so_far = 0usize;
    let deadline = Instant::now() + Duration::from_secs(5);
    while read_so_far < 10 && Instant::now() < deadline {
        match stream.read(&mut handshake[read_so_far..]) {
            Ok(0) => return,
            Ok(n) => read_so_far += n,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            Err(_) => return,
        }
    }
    if read_so_far < 10 {
        return;
    }
    let magic = u16::from_le_bytes([handshake[0], handshake[1]]);
    if magic != TCP_MAGIC_CODE {
        return;
    }
    let room_uid = u64::from_le_bytes([
        handshake[2],
        handshake[3],
        handshake[4],
        handshake[5],
        handshake[6],
        handshake[7],
        handshake[8],
        handshake[9],
    ]);

    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let mut client_id: Option<u32> = None;
    let mut in_buf: Vec<u8> = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];

    'conn: loop {
        if !drain_tcp_outgoing(&mut stream, &rx) {
            break 'conn;
        }

        while in_buf.len() >= 2 {
            let pkt_len = usize::from(u16::from_le_bytes([in_buf[0], in_buf[1]]));
            if pkt_len > MAX_RS_PACKET {
                break 'conn;
            }
            if in_buf.len() < 2 + pkt_len {
                break;
            }
            let payload: Vec<u8> = in_buf.drain(..2 + pkt_len).skip(2).collect();
            client_id =
                handle_rs_packet(&payload, ClientSink::Tcp(tx.clone()), client_id, room_uid);
        }

        if !drain_tcp_outgoing(&mut stream, &rx) {
            break 'conn;
        }

        match stream.read(&mut tmp) {
            Ok(0) => break 'conn,
            Ok(n) => {
                if in_buf.len().saturating_add(n) > MAX_RS_PACKET * 2 {
                    break 'conn;
                }
                in_buf.extend_from_slice(&tmp[..n]);
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            Err(_) => break 'conn,
        }
    }

    if let Some(cid) = client_id {
        lock_ordered(rs_state(), LockLevel::SdkState, "coherence.rs")
            .clients
            .remove(&cid);
    }
}

fn spawn_rs_servers() -> (String, u16) {
    let udp = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).ok();
    let port = udp
        .as_ref()
        .and_then(|s| s.local_addr().ok())
        .map(|a| a.port())
        .unwrap_or(0);

    if let Some(sock) = udp {
        if port != 0 {
            peerparty_core::own::udp(port).forever();
        }
        if let Ok(sender_clone) = sock.try_clone() {
            lock_ordered(rs_state(), LockLevel::SdkState, "coherence.rs").udp_socket =
                Some(sender_clone);
        }
        let _ = std::thread::Builder::new()
            .name("peerparty-coh-rs-udp".into())
            .spawn(move || {
                let mut buf = vec![0u8; MAX_RS_PACKET];
                while let Ok((n, from)) = sock.recv_from(&mut buf) {
                    let existing = lock_ordered(rs_state(), LockLevel::SdkState, "coherence.rs")
                        .udp_by_addr
                        .get(&from)
                        .copied();
                    let _ = handle_rs_packet(&buf[..n], ClientSink::Udp(from), existing, 0);
                }
            });
    }

    if port != 0
        && let Ok(listener) = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))
    {
        peerparty_core::own::tcp(port).forever();
        let _ = std::thread::Builder::new()
            .name("peerparty-coh-rs-tcp".into())
            .spawn(move || {
                for stream in listener.incoming().flatten() {
                    let _ = std::thread::Builder::new()
                        .name("peerparty-coh-rs-conn".into())
                        .spawn(move || serve_tcp_rs_client(stream));
                }
            });
    }

    ("127.0.0.1".to_string(), port)
}

/// Returns `(ip, port)` of the local coherence Replication Server, starting it once.
pub fn rs_endpoint() -> (String, u16) {
    static RS: OnceLock<(String, u16)> = OnceLock::new();
    RS.get_or_init(spawn_rs_servers).clone()
}

/// Allocates a globally unique 64-bit room UID seeded with a per-process random
/// high prefix so separate LAN peers and split-screen instances do not collide.
pub fn next_room_uid() -> u64 {
    static NEXT: OnceLock<AtomicU64> = OnceLock::new();
    let counter = NEXT.get_or_init(|| {
        let mut h = RandomState::new().build_hasher();
        h.write_u32(std::process::id());
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        h.write_u64(nanos);
        // 47-bit random prefix shifted left 16 bits, bit 63 cleared so it stays positive in i64.
        let prefix = (h.finish() & 0x0000_7FFF_FFFF_FFFF).max(1);
        AtomicU64::new((prefix << 16) | 1)
    });
    counter.fetch_add(1, Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tend_header_unreliable_and_reliable_roundtrip() {
        let mut buf = Vec::new();
        let un = TendHeader {
            is_reliable: false,
            packet_id: 0,
            received_id: 0,
            receive_mask: 0,
        };
        un.encode(&mut buf);
        assert_eq!(buf, [0x00]);
        assert_eq!(TendHeader::decode(&buf), Some((un, 1)));

        buf.clear();
        let rel = TendHeader {
            is_reliable: true,
            packet_id: 0x5A5,
            received_id: 0x3C3,
            receive_mask: 0xDEAD_BEEF,
        };
        rel.encode(&mut buf);
        assert_eq!(buf.len(), 7);
        assert_eq!(buf[0] & 0x80, 0x80);
        assert_eq!(TendHeader::decode(&buf), Some((rel, 7)));
    }

    #[test]
    fn brisk_connect_request_parses_and_replies_connect_response() {
        let mut req = Vec::new();
        TendHeader {
            is_reliable: false,
            packet_id: 0,
            received_id: 0,
            receive_mask: 0,
        }
        .encode(&mut req);
        req.push(BRISK_MODE_OOB);
        req.push(OOB_CONNECT_REQ);
        req.extend_from_slice(&12u32.to_le_bytes()); // protocol_version
        req.extend_from_slice(&424242u64.to_le_bytes()); // room_uid
        req.push(4);
        req.extend_from_slice(b"sch1"); // schema_id
        req.extend_from_slice(&5u16.to_le_bytes());
        req.extend_from_slice(b"tok99"); // auth_token
        req.push(3);
        req.extend_from_slice(b"sec"); // room_secret
        req.push(0); // is_simulator
        req.extend_from_slice(&0u32.to_le_bytes()); // scene
        req.push(5);
        req.extend_from_slice(b"1.0.0"); // rs_version
        req.extend_from_slice(&1300u16.to_le_bytes()); // mtu
        req.extend_from_slice(&0u16.to_le_bytes()); // empty custom payload

        let (tx, rx) = mpsc::channel();
        let cid = handle_rs_packet(&req, ClientSink::Tcp(tx), None, 0);
        assert!(cid.is_some());

        let resp = rx.try_recv().expect("ConnectResponse packet");
        let (hdr, len) = TendHeader::decode(&resp).expect("tend");
        assert!(!hdr.is_reliable);
        assert_eq!(resp[len], BRISK_MODE_OOB);
        assert_eq!(resp[len + 1], OOB_CONNECT_RESP);
        let resp_cid =
            u32::from_le_bytes([resp[len + 2], resp[len + 3], resp[len + 4], resp[len + 5]]);
        assert_eq!(Some(resp_cid), cid);
        assert_eq!(resp[len + 6], DEFAULT_SEND_FREQ);
    }

    #[test]
    fn ping_server_echoes_single_byte() {
        let (ip, port) = ping_endpoint();
        assert_ne!(port, 0);
        let client = UdpSocket::bind("127.0.0.1:0").expect("client udp");
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("timeout");
        client
            .send_to(&[0x42], format!("{ip}:{port}"))
            .expect("send");
        let mut buf = [0u8; 8];
        let (n, _) = client.recv_from(&mut buf).expect("recv");
        assert_eq!(n, 1);
        assert_eq!(buf[0], 0x42);
    }

    #[test]
    fn record_incoming_reliable_sets_bit_31_at_distance_32() {
        let (tx, _rx) = mpsc::channel();
        let mut client = RsClient {
            room_uid: 1,
            send_freq: DEFAULT_SEND_FREQ,
            next_out_seq: 1,
            last_in_seq: 0,
            in_mask: 0,
            has_in_seq: false,
            last_seen: Instant::now(),
            sink: ClientSink::Tcp(tx),
        };
        client.record_incoming_reliable(10);
        client.record_incoming_reliable(42);
        assert_eq!(client.last_in_seq, 42);
        assert_eq!(client.in_mask, 1u32 << 31);
    }

    #[test]
    fn kick_request_requires_same_room_authenticated_sender() {
        let make_connect = |room_uid: u64| {
            let mut req = Vec::new();
            TendHeader {
                is_reliable: false,
                packet_id: 0,
                received_id: 0,
                receive_mask: 0,
            }
            .encode(&mut req);
            req.push(BRISK_MODE_OOB);
            req.push(OOB_CONNECT_REQ);
            req.extend_from_slice(&12u32.to_le_bytes());
            req.extend_from_slice(&room_uid.to_le_bytes());
            req.push(0);
            req.extend_from_slice(&0u16.to_le_bytes());
            req.push(0);
            req.push(0);
            req.extend_from_slice(&0u32.to_le_bytes());
            req.push(0);
            req.extend_from_slice(&DEFAULT_MTU.to_le_bytes());
            req.extend_from_slice(&0u16.to_le_bytes());
            req
        };

        let room_a = next_room_uid();
        let room_b = next_room_uid();
        let (tx_a, _rx_a) = mpsc::channel();
        let (tx_b, _rx_b) = mpsc::channel();
        let cid_a = handle_rs_packet(
            &make_connect(room_a),
            ClientSink::Tcp(tx_a.clone()),
            None,
            0,
        )
        .expect("cid_a");
        let cid_b = handle_rs_packet(
            &make_connect(room_b),
            ClientSink::Tcp(tx_b.clone()),
            None,
            0,
        )
        .expect("cid_b");

        let mut kick = Vec::new();
        TendHeader {
            is_reliable: false,
            packet_id: 0,
            received_id: 0,
            receive_mask: 0,
        }
        .encode(&mut kick);
        kick.push(BRISK_MODE_OOB);
        kick.push(OOB_KICK_REQUEST);
        kick.extend_from_slice(&cid_a.to_le_bytes());

        // Unauthenticated sender and cross-room sender must not kick cid_a.
        handle_rs_packet(&kick, ClientSink::Tcp(tx_b.clone()), None, room_a);
        assert_eq!(connected_players_for_room(room_a), 1);
        handle_rs_packet(&kick, ClientSink::Tcp(tx_b), Some(cid_b), room_b);
        assert_eq!(connected_players_for_room(room_a), 1);

        // Same-room sender can kick cid_a.
        handle_rs_packet(&kick, ClientSink::Tcp(tx_a), Some(cid_a), room_a);
        assert_eq!(connected_players_for_room(room_a), 0);

        // Cleanup cid_b
        lock_ordered(rs_state(), LockLevel::SdkState, "coherence.rs")
            .clients
            .remove(&cid_b);
    }

    #[test]
    fn tcp_oversized_frame_cleans_up_client_entry() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let server = std::thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                serve_tcp_rs_client(stream);
            }
        });

        let room_uid = next_room_uid();
        let mut client = TcpStream::connect(addr).expect("connect");
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("timeout");

        let mut hs = Vec::with_capacity(10);
        hs.extend_from_slice(&TCP_MAGIC_CODE.to_le_bytes());
        hs.extend_from_slice(&room_uid.to_le_bytes());
        client.write_all(&hs).expect("handshake");

        // Send minimal ConnectRequest so serve_tcp_rs_client registers a client_id.
        let mut connect = Vec::new();
        TendHeader {
            is_reliable: false,
            packet_id: 0,
            received_id: 0,
            receive_mask: 0,
        }
        .encode(&mut connect);
        connect.push(BRISK_MODE_OOB);
        connect.push(OOB_CONNECT_REQ);
        client
            .write_all(&(connect.len() as u16).to_le_bytes())
            .expect("len");
        client.write_all(&connect).expect("connect");
        client.flush().expect("flush");

        // Wait for ConnectResponse so client_id is definitely registered.
        let mut resp_len = [0u8; 2];
        client.read_exact(&mut resp_len).expect("resp len");
        let rlen = usize::from(u16::from_le_bytes(resp_len));
        let mut resp = vec![0u8; rlen];
        client.read_exact(&mut resp).expect("resp body");
        assert_eq!(connected_players_for_room(room_uid), 1);

        // Send an oversized length prefix (> MAX_RS_PACKET); server must disconnect and clean up.
        let bad_len = (MAX_RS_PACKET as u16 + 1).to_le_bytes();
        let _ = client.write_all(&bad_len);
        let _ = client.flush();
        drop(client);

        server.join().expect("server thread");
        assert_eq!(connected_players_for_room(room_uid), 0);
    }
}
