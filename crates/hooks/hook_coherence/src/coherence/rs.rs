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
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use peerparty_core::PeerId;
use peerparty_core::sync::traced::Mutex;

use crate::sys::lock_order::{LockLevel, lock_ordered};

use super::RS_SOCK;

/// Maximum number of local RS client sessions tracked simultaneously.
const MAX_RS_CLIENTS: usize = 128;
/// Maximum queued outbound packets per TCP RS client.
const TCP_OUT_QUEUE_CAP: usize = 256;
/// Maximum concurrent ping echo TCP connections.
const MAX_PING_CONNS: usize = 32;
/// Maximum concurrent RS TCP connections.
const MAX_RS_CONNS: usize = 64;

struct ConnGuard(Arc<AtomicUsize>);
impl Drop for ConnGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

#[path = "rs_wire.rs"]
mod wire;
#[cfg(test)]
pub use wire::OOB_CONNECT_RESP;
pub use wire::{
    BRISK_MODE_NORMAL, BRISK_MODE_OOB, ConnectInfo, DEFAULT_MTU, DEFAULT_SEND_FREQ, MAX_RS_PACKET,
    OOB_ACK, OOB_CHANGE_SEND_FREQ, OOB_CONNECT_REQ, OOB_DISCONNECT_REQ, OOB_KEEP_ALIVE,
    OOB_KICK_REQUEST, OOB_SHUTDOWN_NOTICE, OOB_VALIDATE_REQ, OOB_VALIDATE_RESP, TCP_MAGIC_CODE,
    TendHeader, encode_connect_response, encode_oob_ack, encode_oob_keep_alive, parse_connect_info,
};

#[derive(Clone)]
enum ClientSink {
    Udp(SocketAddr),
    Tcp(SyncSender<Vec<u8>>),
}

struct RsClient {
    room_uid: u64,
    is_simulator: bool,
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
    room_hosts: HashMap<u64, u32>,
    udp_by_addr: HashMap<SocketAddr, u32>,
    udp_socket: Option<Arc<UdpSocket>>,
}

fn remove_client(st: &mut RsState, cid: u32) -> Option<RsClient> {
    let removed = st.clients.remove(&cid)?;
    if let ClientSink::Udp(a) = removed.sink {
        st.udp_by_addr.remove(&a);
    }
    if st.room_hosts.get(&removed.room_uid) == Some(&cid) {
        let next_host = st
            .clients
            .iter()
            .filter(|(_, c)| c.room_uid == removed.room_uid && c.is_simulator)
            .map(|(k, _)| *k)
            .min();
        if let Some(new_host) = next_host {
            st.room_hosts.insert(removed.room_uid, new_host);
        } else {
            st.room_hosts.remove(&removed.room_uid);
        }
    }
    Some(removed)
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
        ClientSink::Tcp(tx) => match tx.try_send(bytes.to_vec()) {
            Ok(()) | Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {}
        },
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
            {
                let _ = remove_client(&mut st, oldest);
            }
            if let Some(prev) = st.clients.get(&cid)
                && (prev.room_uid != room_uid || (prev.is_simulator && !info.is_simulator))
            {
                let _ = remove_client(&mut st, cid);
            }
            if let ClientSink::Udp(addr) = sink {
                st.udp_by_addr.insert(addr, cid);
            }
            st.clients.insert(
                cid,
                RsClient {
                    room_uid,
                    is_simulator: info.is_simulator,
                    send_freq: DEFAULT_SEND_FREQ,
                    next_out_seq: 1,
                    last_in_seq: 0,
                    in_mask: 0,
                    has_in_seq: false,
                    last_seen: Instant::now(),
                    sink: sink.clone(),
                },
            );
            if info.is_simulator {
                st.room_hosts.entry(room_uid).or_insert(cid);
            }
            let udp = st.udp_socket.clone();
            drop(st);
            if let Some(bridge) = ROOM_BRIDGE.get() {
                (bridge.ensure_remote_room_joined)(room_uid);
            }
            send_to_sink(udp.as_deref(), &sink, &resp);
            Some(cid)
        }
        OOB_KEEP_ALIVE => {
            let mut st = lock_ordered(rs_state(), LockLevel::SdkState, "coherence.rs");
            let ack_hdr = if let Some(cid) = existing_client_id
                && let Some(c) = st.clients.get_mut(&cid)
            {
                ack_for_client(c, tend)
            } else {
                zero_tend_header()
            };
            let udp = st.udp_socket.clone();
            drop(st);
            let ack = encode_oob_ack(ack_hdr);
            let ka = encode_oob_keep_alive();
            send_to_sink(udp.as_deref(), &sink, &ack);
            send_to_sink(udp.as_deref(), &sink, &ka);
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
                ack_for_client(c, tend)
            } else {
                zero_tend_header()
            };
            let udp = st.udp_socket.clone();
            drop(st);
            let ack = encode_oob_ack(ack_hdr);
            send_to_sink(udp.as_deref(), &sink, &ack);
            existing_client_id
        }
        OOB_DISCONNECT_REQ => {
            let left_room = if let Some(cid) = existing_client_id {
                let mut st = lock_ordered(rs_state(), LockLevel::SdkState, "coherence.rs");
                remove_client(&mut st, cid).and_then(|r| {
                    (!st.clients.values().any(|c| c.room_uid == r.room_uid)).then_some(r.room_uid)
                })
            } else {
                None
            };
            if let Some(room_uid) = left_room
                && let Some(bridge) = ROOM_BRIDGE.get()
            {
                (bridge.leave_room_if_remote)(room_uid);
            }
            None
        }
        OOB_KICK_REQUEST => {
            if let Some(sender_cid) = existing_client_id
                && let Some(raw_cid) = payload.get(..4).and_then(|s| <[u8; 4]>::try_from(s).ok())
            {
                let target_cid = u32::from_le_bytes(raw_cid);
                let mut st = lock_ordered(rs_state(), LockLevel::SdkState, "coherence.rs");
                let room_uid = st
                    .clients
                    .get(&sender_cid)
                    .zip(st.clients.get(&target_cid))
                    .and_then(|(s, t)| (s.room_uid == t.room_uid).then_some(s.room_uid));
                if let Some(room_uid) = room_uid {
                    let is_self = sender_cid == target_cid;
                    let is_host = st.room_hosts.get(&room_uid) == Some(&sender_cid);
                    if is_self || is_host {
                        let _ = remove_client(&mut st, target_cid);
                    }
                }
            }
            existing_client_id
        }
        OOB_VALIDATE_REQ | OOB_VALIDATE_RESP | OOB_SHUTDOWN_NOTICE => existing_client_id,
        _ => existing_client_id,
    }
}

fn zero_tend_header() -> TendHeader {
    TendHeader {
        is_reliable: false,
        packet_id: 0,
        received_id: 0,
        receive_mask: 0,
    }
}

fn ack_for_client(c: &mut RsClient, tend: TendHeader) -> TendHeader {
    c.last_seen = Instant::now();
    if tend.is_reliable {
        c.record_incoming_reliable(tend.packet_id);
        c.next_reliable_header()
    } else {
        zero_tend_header()
    }
}

fn handle_normal_mode(tend: TendHeader, normal_payload: &[u8], sender_cid: Option<u32>) {
    let Some(cid) = sender_cid else {
        return;
    };

    let room_uid = {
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

        // Collect all other local clients in the same room (split-screen / multi-instance).
        let mut targets: Vec<(ClientSink, Vec<u8>)> = Vec::new();
        for (&other_cid, other) in &mut st.clients {
            if other_cid == cid || other.room_uid != room_uid {
                continue;
            }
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
        let udp = st.udp_socket.clone();
        drop(st);
        if let Some(hdr) = ack_hdr {
            let ack = encode_oob_ack(hdr);
            send_to_sink(udp.as_deref(), &sender_sink, &ack);
        }
        for (target_sink, pkt) in &targets {
            send_to_sink(udp.as_deref(), target_sink, pkt);
        }
        room_uid
    };

    // Relay across PeerParty LAN P2P channel to remote room members.
    if let Some(lan) = crate::net::lan_if_started() {
        let mut wire = Vec::with_capacity(13 + normal_payload.len());
        wire.extend_from_slice(&room_uid.to_le_bytes());
        wire.extend_from_slice(&cid.to_le_bytes());
        wire.push(u8::from(tend.is_reliable));
        wire.extend_from_slice(normal_payload);
        let me = lan.me();
        let Some(recipients) = ROOM_BRIDGE
            .get()
            .and_then(|bridge| (bridge.room_member_peers)(room_uid))
        else {
            return;
        };
        for peer in recipients {
            if peer != me {
                let _ = lan.send(
                    peer,
                    RS_SOCK,
                    0,
                    &wire,
                    peerparty_core::SendOpts::reliable(tend.is_reliable)
                        .with_allow_delayed(tend.is_reliable),
                );
            }
        }
    }
}

/// Ingests a relayed Replication Server NormalMode packet from a remote PeerParty LAN peer.
pub fn ingest_lan_rs_packet(from: PeerId, data: &[u8]) {
    let Some(lan) = crate::net::lan_if_started() else {
        return;
    };
    if !lan.peers().iter().any(|(p, _)| *p == from) {
        return;
    }
    if data.len() < 14 || data.len() > MAX_RS_PACKET + 13 {
        return;
    }
    let Some(room_bytes) = data.get(..8).and_then(|b| b.try_into().ok()) else {
        return;
    };
    let room_uid = u64::from_le_bytes(room_bytes);
    let is_reliable = data.get(12).is_some_and(|&b| b != 0);
    let Some(payload) = data.get(13..) else {
        return;
    };
    let Some(members) = ROOM_BRIDGE
        .get()
        .and_then(|bridge| (bridge.room_member_peers)(room_uid))
    else {
        return;
    };
    if !members.contains(&from) {
        return;
    }

    let mut st = lock_ordered(rs_state(), LockLevel::SdkState, "coherence.rs");
    let mut outbound: Vec<(ClientSink, Vec<u8>)> = Vec::new();
    for c in st.clients.values_mut() {
        if c.room_uid != room_uid {
            continue;
        }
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
    let udp = st.udp_socket.clone();
    drop(st);
    for (sink, pkt) in &outbound {
        send_to_sink(udp.as_deref(), sink, pkt);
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
        if let Err(e) = std::thread::Builder::new()
            .name("peerparty-coh-ping-udp".into())
            .spawn(move || {
                let mut buf = [0u8; 64];
                while let Ok((n, from)) = sock.recv_from(&mut buf) {
                    if n >= 1
                        && let Some(pkt) = buf.get(..n)
                    {
                        let _ = sock.send_to(pkt, from);
                    }
                }
            })
        {
            peerparty_hook_rt::log!("coherence ping: failed to spawn udp thread: {e}");
        }
    }

    // Bind TCP ping echo on the same port if available (PingClient supports UDP and TCP).
    if port != 0
        && let Ok(listener) = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))
    {
        peerparty_core::own::tcp(port).forever();
        if let Err(e) = std::thread::Builder::new()
            .name("peerparty-coh-ping-tcp".into())
            .spawn(move || {
                let active = Arc::new(AtomicUsize::new(0));
                for stream in listener.incoming().flatten() {
                    if active
                        .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                            (n < MAX_PING_CONNS).then_some(n + 1)
                        })
                        .is_err()
                    {
                        continue;
                    }
                    let guard = ConnGuard(Arc::clone(&active));
                    if let Err(e) = std::thread::Builder::new()
                        .name("peerparty-coh-ping-conn".into())
                        .spawn(move || {
                            let _guard = guard;
                            let mut s = stream;
                            let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
                            let mut b = [0u8; 16];
                            if let Ok(n) = s.read(&mut b)
                                && let Some(data) = b.get(..n)
                                && !data.is_empty()
                            {
                                let _ = s.write_all(data);
                                let _ = s.flush();
                            }
                        })
                    {
                        peerparty_hook_rt::log!("coherence ping: failed to spawn tcp conn: {e}");
                    }
                }
            })
        {
            peerparty_hook_rt::log!("coherence ping: failed to spawn tcp thread: {e}");
        }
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
        let Some(dst) = handshake.get_mut(read_so_far..) else {
            break;
        };
        match stream.read(dst) {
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

    let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(TCP_OUT_QUEUE_CAP);
    let mut client_id: Option<u32> = None;
    let mut in_buf: Vec<u8> = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];

    'conn: loop {
        if !drain_tcp_outgoing(&mut stream, &rx) {
            break 'conn;
        }

        let mut cursor = 0;
        while let Some(rem) = in_buf.get(cursor..)
            && let Some(len_bytes) = rem.get(..2).and_then(|b| b.try_into().ok())
        {
            let pkt_len = usize::from(u16::from_le_bytes(len_bytes));
            if pkt_len > MAX_RS_PACKET {
                break 'conn;
            }
            let Some(payload) = rem.get(2..2 + pkt_len) else {
                break;
            };
            cursor += 2 + pkt_len;
            client_id = handle_rs_packet(payload, ClientSink::Tcp(tx.clone()), client_id, room_uid);
        }
        if cursor == in_buf.len() {
            in_buf.clear();
        } else if cursor > 0 {
            in_buf.drain(..cursor);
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
                if let Some(chunk) = tmp.get(..n) {
                    in_buf.extend_from_slice(chunk);
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            Err(_) => break 'conn,
        }
    }

    let left_room = if let Some(cid) = client_id {
        let mut st = lock_ordered(rs_state(), LockLevel::SdkState, "coherence.rs");
        remove_client(&mut st, cid).and_then(|r| {
            (!st.clients.values().any(|c| c.room_uid == r.room_uid)).then_some(r.room_uid)
        })
    } else {
        None
    };
    if let Some(room_uid) = left_room
        && let Some(bridge) = ROOM_BRIDGE.get()
    {
        (bridge.leave_room_if_remote)(room_uid);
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
                Some(Arc::new(sender_clone));
        }
        if let Err(e) = std::thread::Builder::new()
            .name("peerparty-coh-rs-udp".into())
            .spawn(move || {
                let mut buf = vec![0u8; MAX_RS_PACKET];
                while let Ok((n, from)) = sock.recv_from(&mut buf) {
                    let Some(pkt) = buf.get(..n) else {
                        continue;
                    };
                    let existing = lock_ordered(rs_state(), LockLevel::SdkState, "coherence.rs")
                        .udp_by_addr
                        .get(&from)
                        .copied();
                    let _ = handle_rs_packet(pkt, ClientSink::Udp(from), existing, 0);
                }
            })
        {
            peerparty_hook_rt::log!("coherence rs: failed to spawn udp thread: {e}");
        }
    }

    if port != 0
        && let Ok(listener) = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))
    {
        peerparty_core::own::tcp(port).forever();
        if let Err(e) = std::thread::Builder::new()
            .name("peerparty-coh-rs-tcp".into())
            .spawn(move || {
                let active = Arc::new(AtomicUsize::new(0));
                for stream in listener.incoming().flatten() {
                    if active
                        .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                            (n < MAX_RS_CONNS).then_some(n + 1)
                        })
                        .is_err()
                    {
                        continue;
                    }
                    let guard = ConnGuard(Arc::clone(&active));
                    if let Err(e) = std::thread::Builder::new()
                        .name("peerparty-coh-rs-conn".into())
                        .spawn(move || {
                            let _guard = guard;
                            serve_tcp_rs_client(stream);
                        })
                    {
                        peerparty_hook_rt::log!("coherence rs: failed to spawn tcp conn: {e}");
                    }
                }
            })
        {
            peerparty_hook_rt::log!("coherence rs: failed to spawn tcp thread: {e}");
        }
    }

    ("127.0.0.1".to_string(), port)
}

#[derive(Clone, Copy)]
pub(super) struct RoomBridge {
    pub ensure_remote_room_joined: fn(u64),
    pub leave_room_if_remote: fn(u64),
    pub room_member_peers: fn(u64) -> Option<Vec<peerparty_core::PeerId>>,
}

static ROOM_BRIDGE: OnceLock<RoomBridge> = OnceLock::new();

pub(super) fn set_room_bridge(bridge: RoomBridge) {
    let _ = ROOM_BRIDGE.set(bridge);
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
#[path = "rs_tests.rs"]
mod tests;
