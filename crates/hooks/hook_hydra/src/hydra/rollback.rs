//! Embedded local UDP rollback match server/relay for WB Games Hydra titles.
//!
//! Wire format: 5-byte little-endian header (`type: u8`, `sequence: u32 LE`) followed by
//! typed little-endian payloads. Respects client parser bounds (`MAX_SLOTS = 4`,
//! `MAX_FRAMES_PER_SLOT = 30`) so relayed `PlayerInput` packets never overflow client
//! buffers. Registers its bound UDP port with `peerparty_core::own::udp`.

use std::collections::{BTreeMap, HashMap};
use std::net::{SocketAddr, UdpSocket};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::{Duration, Instant};

use peerparty_core::sync::traced::Mutex;

use crate::sys::lock_order::{LockLevel, lock_ordered};

/// Default UDP rollback match server port.
pub const DEFAULT_PORT: u16 = 41234;
/// Maximum player slots carried in a `PlayerInput` packet.
pub const MAX_SLOTS: usize = 4;
/// Maximum frame inputs per player slot in a single `PlayerInput` packet.
pub const MAX_FRAMES_PER_SLOT: usize = 30;
/// Default match duration in 60 Hz frames (10 minutes).
pub const MATCH_DURATION_FRAMES: u32 = 36_000;
/// Default player configuration words sent in `PlayersConfigurationData`.
const PLAYER_CONFIG_VALUES: [u16; 4] = [0, 256, 513, 769];
/// Maximum concurrent active rollback matches retained in memory.
const MAX_MATCHES: usize = 32;
/// Maximum unverified matches auto-created by `NewConnection` packets.
const MAX_UNVERIFIED_MATCHES: usize = 8;
/// Maximum buffered input history frames per player slot.
const MAX_INPUT_HISTORY: usize = 128;
/// Idle timeout after which an inactive match is evicted.
const MATCH_IDLE_TTL: Duration = Duration::from_secs(300);

/// Client -> Server UDP message type IDs.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClientMsgType {
    NewConnection = 1,
    Input = 2,
    PlayerInputAck = 3,
    MatchResult = 4,
    QualityData = 5,
    Disconnecting = 6,
    ReadyToStartMatch = 8,
    PlayerDisconnectedAck = 9,
}

impl ClientMsgType {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::NewConnection),
            2 => Some(Self::Input),
            3 => Some(Self::PlayerInputAck),
            4 => Some(Self::MatchResult),
            5 => Some(Self::QualityData),
            6 => Some(Self::Disconnecting),
            8 => Some(Self::ReadyToStartMatch),
            9 => Some(Self::PlayerDisconnectedAck),
            _ => None,
        }
    }
}

/// Server -> Client UDP message type IDs.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[expect(dead_code, reason = "documents full wire enum variant table")]
pub enum ServerMsgType {
    NewConnectionReply = 1,
    StartGame = 2,
    InputAck = 3,
    PlayerInput = 4,
    EndOfMatchAck = 5,
    RequestQualityData = 6,
    PlayersStatus = 7,
    Kick = 8,
    ChecksumAck = 9,
    PlayersConfigurationData = 10,
    PlayerDisconnected = 11,
    ChangePort = 12,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientPacket {
    NewConnection {
        version: u16,
        team_id: u16,
        player_index: u16,
        match_id: String,
        key: String,
        env_id: String,
    },
    Input {
        start_frame: u32,
        client_frame: u32,
        inputs: Vec<u32>,
        checksums: Vec<u32>,
    },
    PlayerInputAck {
        ack_frames: Vec<u32>,
        server_seq: u32,
    },
    MatchResult {
        num_players: u8,
        last_checksum: u32,
        winning_team: u8,
    },
    QualityData {
        server_seq: u32,
    },
    Disconnecting {
        reason: u8,
    },
    ReadyToStartMatch {
        ready: u8,
    },
    PlayerDisconnectedAck {
        disconnected_idx: u8,
    },
}

fn read_u16_le(buf: &[u8], off: &mut usize) -> Option<u16> {
    let end = off.checked_add(2)?;
    if end > buf.len() {
        return None;
    }
    let v = u16::from_le_bytes([buf[*off], buf[*off + 1]]);
    *off = end;
    Some(v)
}

fn read_u32_le(buf: &[u8], off: &mut usize) -> Option<u32> {
    let end = off.checked_add(4)?;
    if end > buf.len() {
        return None;
    }
    let v = u32::from_le_bytes([buf[*off], buf[*off + 1], buf[*off + 2], buf[*off + 3]]);
    *off = end;
    Some(v)
}

fn read_fixed_ascii(buf: &[u8], off: &mut usize, width: usize) -> Option<String> {
    let end = (*off).checked_add(width)?;
    if end > buf.len() {
        return None;
    }
    let slice = &buf[*off..end];
    let nul = slice.iter().position(|b| *b == 0).unwrap_or(slice.len());
    let s = String::from_utf8_lossy(&slice[..nul]).into_owned();
    *off = end;
    Some(s)
}

/// Parses a client->server rollback UDP datagram.
pub fn parse_client_packet(buf: &[u8]) -> Option<(u32, ClientPacket)> {
    if buf.len() < 5 {
        return None;
    }
    let kind = ClientMsgType::from_u8(buf[0])?;
    let seq = u32::from_le_bytes([buf[1], buf[2], buf[3], buf[4]]);
    let mut off = 5usize;
    let pkt = match kind {
        ClientMsgType::NewConnection => {
            let version = read_u16_le(buf, &mut off)?;
            let team_id = read_u16_le(buf, &mut off)?;
            let player_index = read_u16_le(buf, &mut off)?;
            let match_id = read_fixed_ascii(buf, &mut off, 25)?;
            let key = read_fixed_ascii(buf, &mut off, 45)?;
            let env_id = read_fixed_ascii(buf, &mut off, 25)?;
            ClientPacket::NewConnection {
                version,
                team_id,
                player_index,
                match_id,
                key,
                env_id,
            }
        }
        ClientMsgType::Input => {
            let start_frame = read_u32_le(buf, &mut off)?;
            let client_frame = read_u32_le(buf, &mut off)?;
            if off + 2 > buf.len() {
                return None;
            }
            let num_frames = buf[off] as usize;
            let num_checksums = buf[off + 1] as usize;
            if num_frames > MAX_FRAMES_PER_SLOT || num_checksums > MAX_FRAMES_PER_SLOT {
                return None;
            }
            off += 2;
            let needed = num_frames.saturating_add(num_checksums).saturating_mul(4);
            if off.checked_add(needed)? > buf.len() {
                return None;
            }
            let mut inputs = Vec::with_capacity(num_frames);
            for _ in 0..num_frames {
                inputs.push(read_u32_le(buf, &mut off)?);
            }
            let mut checksums = Vec::with_capacity(num_checksums);
            for _ in 0..num_checksums {
                checksums.push(read_u32_le(buf, &mut off)?);
            }
            ClientPacket::Input {
                start_frame,
                client_frame,
                inputs,
                checksums,
            }
        }
        ClientMsgType::PlayerInputAck => {
            if off >= buf.len() {
                return None;
            }
            let n = buf[off] as usize;
            if n > MAX_SLOTS {
                return None;
            }
            off += 1;
            let mut ack_frames = Vec::with_capacity(n);
            for _ in 0..n {
                ack_frames.push(read_u32_le(buf, &mut off)?);
            }
            let server_seq = read_u32_le(buf, &mut off)?;
            ClientPacket::PlayerInputAck {
                ack_frames,
                server_seq,
            }
        }
        ClientMsgType::MatchResult => {
            if off + 6 > buf.len() {
                return None;
            }
            let num_players = buf[off];
            off += 1;
            let last_checksum = read_u32_le(buf, &mut off)?;
            let winning_team = buf[off];
            ClientPacket::MatchResult {
                num_players,
                last_checksum,
                winning_team,
            }
        }
        ClientMsgType::QualityData => {
            let server_seq = read_u32_le(buf, &mut off)?;
            ClientPacket::QualityData { server_seq }
        }
        ClientMsgType::Disconnecting => {
            if off >= buf.len() {
                return None;
            }
            ClientPacket::Disconnecting { reason: buf[off] }
        }
        ClientMsgType::ReadyToStartMatch => {
            if off >= buf.len() {
                return None;
            }
            ClientPacket::ReadyToStartMatch { ready: buf[off] }
        }
        ClientMsgType::PlayerDisconnectedAck => {
            if off >= buf.len() {
                return None;
            }
            ClientPacket::PlayerDisconnectedAck {
                disconnected_idx: buf[off],
            }
        }
    };
    Some((seq, pkt))
}

fn begin_server_packet(kind: ServerMsgType, seq: u32, extra_cap: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(5 + extra_cap);
    out.push(kind as u8);
    out.extend_from_slice(&seq.to_le_bytes());
    out
}

pub fn encode_new_connection_reply(
    seq: u32,
    success: u8,
    match_num_players: u8,
    player_index: u8,
    match_duration_frames: u32,
) -> Vec<u8> {
    let mut out = begin_server_packet(ServerMsgType::NewConnectionReply, seq, 9);
    out.push(success);
    out.push(match_num_players);
    out.push(player_index);
    out.extend_from_slice(&match_duration_frames.to_le_bytes());
    out.push(0); // track_missing_players
    out.push(0); // validation_debug_mode
    out
}

pub fn encode_start_game(seq: u32) -> Vec<u8> {
    begin_server_packet(ServerMsgType::StartGame, seq, 0)
}

pub fn encode_end_of_match_ack(seq: u32) -> Vec<u8> {
    begin_server_packet(ServerMsgType::EndOfMatchAck, seq, 0)
}

pub fn encode_input_ack(seq: u32, ack_frame: u32) -> Vec<u8> {
    let mut out = begin_server_packet(ServerMsgType::InputAck, seq, 4);
    out.extend_from_slice(&ack_frame.to_le_bytes());
    out
}

pub fn encode_players_config(seq: u32, num_players: u8) -> Vec<u8> {
    let mp = usize::from(num_players).clamp(1, MAX_SLOTS);
    let mut out = begin_server_packet(ServerMsgType::PlayersConfigurationData, seq, 1 + mp * 2);
    out.push(mp as u8);
    for i in 0..mp {
        let val = PLAYER_CONFIG_VALUES[i % PLAYER_CONFIG_VALUES.len()];
        out.extend_from_slice(&val.to_le_bytes());
    }
    out
}

pub fn encode_players_status(seq: u32, num_players: u8) -> Vec<u8> {
    let mp = usize::from(num_players).clamp(1, MAX_SLOTS);
    let mut out = begin_server_packet(ServerMsgType::PlayersStatus, seq, 1 + mp * 2);
    out.push(mp as u8);
    for _ in 0..mp {
        out.extend_from_slice(&1i16.to_le_bytes());
    }
    out
}

pub fn encode_player_disconnected(seq: u32, player_index: u8, frame: u32) -> Vec<u8> {
    let mut out = begin_server_packet(ServerMsgType::PlayerDisconnected, seq, 8);
    out.push(player_index);
    out.push(1); // should_ai_take_control
    out.extend_from_slice(&frame.to_le_bytes());
    out.extend_from_slice(&u16::from(player_index).to_le_bytes());
    out
}

/// Encodes a `PlayerInput` server->client packet respecting client slot/frame limits.
pub fn encode_player_input(
    seq: u32,
    num_players: u8,
    start_frames: &[u32],
    inputs_per_slot: &[Vec<u32>],
    checksum_ack_frame: u32,
) -> Vec<u8> {
    let mp = usize::from(num_players).clamp(1, MAX_SLOTS);
    let mut out = begin_server_packet(ServerMsgType::PlayerInput, seq, 32 + mp * 16);
    out.push(mp as u8);
    for i in 0..mp {
        let sf = start_frames.get(i).copied().unwrap_or(0);
        out.extend_from_slice(&sf.to_le_bytes());
    }
    for i in 0..mp {
        let nf = inputs_per_slot
            .get(i)
            .map_or(0, |v| v.len().min(MAX_FRAMES_PER_SLOT)) as u8;
        out.push(nf);
    }
    out.extend_from_slice(&0u16.to_le_bytes()); // num_predicted_overrides
    out.extend_from_slice(&0u16.to_le_bytes()); // num_zeroed_overrides
    out.extend_from_slice(&1i16.to_le_bytes()); // ping (ms)
    out.extend_from_slice(&0i16.to_le_bytes()); // packet_loss_percent
    out.extend_from_slice(&0i16.to_le_bytes()); // rift * 100
    out.extend_from_slice(&checksum_ack_frame.to_le_bytes());
    for i in 0..mp {
        if let Some(arr) = inputs_per_slot.get(i) {
            for &word in arr.iter().take(MAX_FRAMES_PER_SLOT) {
                out.extend_from_slice(&word.to_le_bytes());
            }
        }
    }
    out
}

struct RollbackPlayer {
    addr: SocketAddr,
    player_index: u8,
    ready: bool,
    last_frame: u32,
    frames: BTreeMap<u32, u32>,
}

struct RollbackMatch {
    expected_players: u8,
    expected_key: Option<String>,
    started: bool,
    server_seq: u32,
    last_activity: Instant,
    players: Vec<RollbackPlayer>,
}

impl RollbackMatch {
    fn next_seq(&mut self) -> u32 {
        self.server_seq = self.server_seq.wrapping_add(1);
        self.server_seq
    }
}

#[derive(Default)]
struct RollbackState {
    matches: HashMap<String, RollbackMatch>,
    addr_to_match: HashMap<SocketAddr, String>,
    next_expire: Option<Instant>,
}

impl RollbackState {
    fn note_activity(&mut self, last_activity: Instant) {
        if let Some(exp) = last_activity.checked_add(MATCH_IDLE_TTL) {
            self.next_expire = Some(self.next_expire.map_or(exp, |cur| cur.min(exp)));
        }
    }
}

fn state() -> &'static Mutex<RollbackState> {
    static STATE: OnceLock<Mutex<RollbackState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("hydra.rollback", RollbackState::default()))
}

static BOUND_PORT: AtomicU16 = AtomicU16::new(0);

/// Returns the bound local UDP rollback server port (starting the server if needed).
pub fn port() -> u16 {
    let p = BOUND_PORT.load(Ordering::Acquire);
    if p != 0 {
        return p;
    }
    ensure_started()
}

fn evict_idle_matches_at(st: &mut RollbackState, now: Instant) {
    if st.next_expire.is_none_or(|t| now < t) {
        return;
    }
    let before = st.matches.len();
    let mut next_expire: Option<Instant> = None;
    st.matches.retain(|_, m| {
        let keep = now.duration_since(m.last_activity) < MATCH_IDLE_TTL;
        if keep && let Some(exp) = m.last_activity.checked_add(MATCH_IDLE_TTL) {
            next_expire = Some(next_expire.map_or(exp, |cur| cur.min(exp)));
        }
        keep
    });
    st.next_expire = next_expire;
    if st.matches.len() != before {
        st.addr_to_match
            .retain(|_, mid| st.matches.contains_key(mid));
    }
}

/// Registers an expected match before clients connect.
pub fn register_match(match_id: &str, expected_players: u8, expected_key: Option<&str>) {
    let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.rollback");
    let now = Instant::now();
    evict_idle_matches_at(&mut st, now);
    if st.matches.contains_key(match_id) {
        return;
    }
    if st.matches.len() >= MAX_MATCHES {
        let victim = st
            .matches
            .iter()
            .filter(|(_, m)| m.expected_key.is_none())
            .min_by_key(|(_, m)| m.last_activity)
            .map(|(id, _)| id.clone());
        let Some(vid) = victim else { return };
        st.matches.remove(&vid);
        st.addr_to_match.retain(|_, mid| mid != &vid);
    }
    st.matches.insert(
        match_id.to_string(),
        RollbackMatch {
            expected_players: expected_players.clamp(1, MAX_SLOTS as u8),
            expected_key: expected_key.filter(|k| !k.is_empty()).map(str::to_string),
            started: false,
            server_seq: 0,
            last_activity: now,
            players: Vec::new(),
        },
    );
    st.note_activity(now);
}

/// Starts the embedded local UDP rollback match server once and returns its bound port.
pub fn ensure_started() -> u16 {
    static STARTED: OnceLock<u16> = OnceLock::new();
    *STARTED.get_or_init(|| {
        let sock =
            UdpSocket::bind(("0.0.0.0", DEFAULT_PORT)).or_else(|_| UdpSocket::bind(("0.0.0.0", 0)));
        let Ok(sock) = sock else {
            crate::log!("hydra rollback server: failed to bind UDP socket");
            return 0;
        };
        let Ok(local_addr) = sock.local_addr() else {
            crate::log!("hydra rollback server: failed to inspect bound UDP socket");
            return 0;
        };
        let bound = local_addr.port();
        BOUND_PORT.store(bound, Ordering::Release);
        peerparty_core::own::udp(bound).forever();
        let _ = sock.set_read_timeout(Some(Duration::from_millis(250)));
        if let Err(err) = std::thread::Builder::new()
            .name("hydra-rollback-udp".into())
            .spawn(move || serve_loop(sock))
        {
            crate::log!("hydra: failed to spawn hydra-rollback-udp thread: {err}");
        }
        crate::log!("hydra rollback UDP server listening on 0.0.0.0:{bound}");
        bound
    })
}

fn serve_loop(sock: UdpSocket) {
    let mut buf = [0u8; 2048];
    loop {
        let (n, src) = match sock.recv_from(&mut buf) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let Some((_seq, pkt)) = parse_client_packet(&buf[..n]) else {
            continue;
        };
        let replies = handle_packet(src, pkt);
        for (dst, payload) in replies {
            let _ = sock.send_to(&payload, dst);
        }
    }
}

fn leave_other_match(st: &mut RollbackState, src: SocketAddr, mid: &str) {
    if let Some(old_mid) = st.addr_to_match.get(&src).cloned()
        && old_mid != mid
    {
        if let Some(old_m) = st.matches.get_mut(&old_mid) {
            old_m.players.retain(|p| p.addr != src);
            if old_m.players.is_empty() {
                st.matches.remove(&old_mid);
            }
        }
        st.addr_to_match.remove(&src);
    }
}

fn handle_packet(src: SocketAddr, pkt: ClientPacket) -> Vec<(SocketAddr, Vec<u8>)> {
    let mut out = Vec::new();
    let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.rollback");
    match pkt {
        ClientPacket::NewConnection {
            player_index,
            match_id,
            key,
            ..
        } => {
            let mid = if match_id.is_empty() {
                "default-lan-match".to_string()
            } else {
                match_id
            };
            let now = Instant::now();
            evict_idle_matches_at(&mut st, now);
            if st
                .matches
                .get(&mid)
                .and_then(|m| m.expected_key.as_deref())
                .is_some_and(|exp| !exp.is_empty() && exp != key)
            {
                return out;
            }
            leave_other_match(&mut st, src, &mid);
            if !st.matches.contains_key(&mid) {
                let unverified = st
                    .matches
                    .values()
                    .filter(|m| m.expected_key.is_none())
                    .count();
                if st.matches.len() >= MAX_MATCHES || unverified >= MAX_UNVERIFIED_MATCHES {
                    return out;
                }
            }
            let m = st
                .matches
                .entry(mid.clone())
                .or_insert_with(|| RollbackMatch {
                    expected_players: 2,
                    expected_key: None,
                    started: false,
                    server_seq: 0,
                    last_activity: now,
                    players: Vec::new(),
                });
            m.last_activity = now;
            let assigned = if let Some(existing) = m.players.iter_mut().find(|p| p.addr == src) {
                existing.player_index
            } else if m.players.len() < MAX_SLOTS {
                let desired = (player_index as u8).min((MAX_SLOTS - 1) as u8);
                let taken = m.players.iter().any(|p| p.player_index == desired);
                let idx = if taken {
                    (0..MAX_SLOTS as u8)
                        .find(|cand| !m.players.iter().any(|p| p.player_index == *cand))
                        .unwrap_or(0)
                } else {
                    desired
                };
                m.players.push(RollbackPlayer {
                    addr: src,
                    player_index: idx,
                    ready: false,
                    last_frame: 0,
                    frames: BTreeMap::new(),
                });
                idx
            } else {
                st.note_activity(now);
                return out;
            };
            let num_players = (m.players.len() as u8)
                .max(m.expected_players)
                .min(MAX_SLOTS as u8);
            let s1 = m.next_seq();
            out.push((
                src,
                encode_new_connection_reply(s1, 1, num_players, assigned, MATCH_DURATION_FRAMES),
            ));
            let s2 = m.next_seq();
            out.push((src, encode_players_config(s2, num_players)));
            st.note_activity(now);
            st.addr_to_match.insert(src, mid);
        }
        ClientPacket::ReadyToStartMatch { ready } => {
            let Some(mid) = st.addr_to_match.get(&src).cloned() else {
                return out;
            };
            let now = Instant::now();
            let mut touched = false;
            if let Some(m) = st.matches.get_mut(&mid) {
                m.last_activity = now;
                touched = true;
                if let Some(p) = m.players.iter_mut().find(|p| p.addr == src) {
                    p.ready = ready != 0;
                }
                let all_ready = !m.players.is_empty() && m.players.iter().all(|p| p.ready);
                if all_ready && !m.started {
                    m.started = true;
                    let num_players = (m.players.len() as u8).clamp(1, MAX_SLOTS as u8);
                    let addrs: Vec<SocketAddr> = m.players.iter().map(|p| p.addr).collect();
                    let cfg_seq = m.next_seq();
                    let cfg_pkt = encode_players_config(cfg_seq, num_players);
                    let start_seq = m.next_seq();
                    let start_pkt = encode_start_game(start_seq);
                    for dst in addrs {
                        out.push((dst, cfg_pkt.clone()));
                        out.push((dst, start_pkt.clone()));
                    }
                }
            }
            if touched {
                st.note_activity(now);
            }
        }
        ClientPacket::Input {
            start_frame,
            inputs,
            ..
        } => {
            let Some(mid) = st.addr_to_match.get(&src).cloned() else {
                return out;
            };
            let now = Instant::now();
            let mut touched = false;
            if let Some(m) = st.matches.get_mut(&mid) {
                m.last_activity = now;
                touched = true;
                let mut ack_frame = start_frame;
                if let Some(p) = m.players.iter_mut().find(|p| p.addr == src) {
                    for (i, &word) in inputs.iter().take(MAX_FRAMES_PER_SLOT).enumerate() {
                        let f = start_frame.saturating_add(i as u32);
                        p.frames.insert(f, word);
                        if f >= p.last_frame {
                            p.last_frame = f;
                        }
                        ack_frame = f;
                    }
                    while p.frames.len() > MAX_INPUT_HISTORY {
                        if let Some(first_key) = p.frames.keys().next().copied() {
                            p.frames.remove(&first_key);
                        } else {
                            break;
                        }
                    }
                }
                let ack_seq = m.next_seq();
                out.push((src, encode_input_ack(ack_seq, ack_frame)));

                let max_idx_count = m
                    .players
                    .iter()
                    .map(|p| p.player_index.saturating_add(1))
                    .max()
                    .unwrap_or(1);
                let mp = (m.players.len() as u8)
                    .max(max_idx_count)
                    .clamp(1, MAX_SLOTS as u8);
                let mut start_frames = vec![0u32; usize::from(mp)];
                let mut slots: Vec<Vec<u32>> = vec![Vec::new(); usize::from(mp)];
                for p in &m.players {
                    let slot = usize::from(p.player_index);
                    if slot < usize::from(mp) {
                        let tail_start = p
                            .frames
                            .keys()
                            .next_back()
                            .copied()
                            .unwrap_or(0)
                            .saturating_sub((MAX_FRAMES_PER_SLOT as u32).saturating_sub(1));
                        let mut first_f = None;
                        for (&f, &w) in p.frames.range(tail_start..) {
                            if first_f.is_none() {
                                first_f = Some(f);
                            }
                            slots[slot].push(w);
                            if slots[slot].len() >= MAX_FRAMES_PER_SLOT {
                                break;
                            }
                        }
                        start_frames[slot] = first_f.unwrap_or(0);
                    }
                }
                let addrs: Vec<SocketAddr> = m.players.iter().map(|p| p.addr).collect();
                let bcast_seq = m.next_seq();
                let bcast = encode_player_input(bcast_seq, mp, &start_frames, &slots, ack_frame);
                for dst in addrs {
                    out.push((dst, bcast.clone()));
                }
            }
            if touched {
                st.note_activity(now);
            }
        }
        ClientPacket::QualityData { .. } => {
            let Some(mid) = st.addr_to_match.get(&src).cloned() else {
                return out;
            };
            let now = Instant::now();
            let mut touched = false;
            if let Some(m) = st.matches.get_mut(&mid) {
                m.last_activity = now;
                touched = true;
                let num_players = (m.players.len() as u8).clamp(1, MAX_SLOTS as u8);
                let seq = m.next_seq();
                out.push((src, encode_players_status(seq, num_players)));
            }
            if touched {
                st.note_activity(now);
            }
        }
        ClientPacket::MatchResult { .. } => {
            let Some(mid) = st.addr_to_match.get(&src).cloned() else {
                return out;
            };
            let now = Instant::now();
            let mut touched = false;
            if let Some(m) = st.matches.get_mut(&mid) {
                m.last_activity = now;
                touched = true;
                let seq = m.next_seq();
                out.push((src, encode_end_of_match_ack(seq)));
            }
            if touched {
                st.note_activity(now);
            }
        }
        ClientPacket::Disconnecting { .. } => {
            if let Some(mid) = st.addr_to_match.remove(&src)
                && let Some(m) = st.matches.get_mut(&mid)
                && let Some(pos) = m.players.iter().position(|p| p.addr == src)
            {
                let leaving = m.players.remove(pos);
                let addrs: Vec<SocketAddr> = m.players.iter().map(|p| p.addr).collect();
                let seq = m.next_seq();
                let pkt = encode_player_disconnected(seq, leaving.player_index, leaving.last_frame);
                for dst in addrs {
                    out.push((dst, pkt.clone()));
                }
                if m.players.is_empty() {
                    st.matches.remove(&mid);
                }
            }
        }
        ClientPacket::PlayerInputAck { .. } | ClientPacket::PlayerDisconnectedAck { .. } => {}
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_new_connection_and_input_packets() {
        let mut raw = Vec::new();
        raw.push(ClientMsgType::NewConnection as u8);
        raw.extend_from_slice(&7u32.to_le_bytes());
        raw.extend_from_slice(&1u16.to_le_bytes()); // version
        raw.extend_from_slice(&0u16.to_le_bytes()); // team
        raw.extend_from_slice(&1u16.to_le_bytes()); // player_index
        let mut mid = [0u8; 25];
        mid[..6].copy_from_slice(b"match1");
        raw.extend_from_slice(&mid);
        let mut key = [0u8; 45];
        key[..4].copy_from_slice(b"key1");
        raw.extend_from_slice(&key);
        let mut env = [0u8; 25];
        env[..3].copy_from_slice(b"lan");
        raw.extend_from_slice(&env);

        let (seq, pkt) = parse_client_packet(&raw).expect("parse new conn");
        assert_eq!(seq, 7);
        assert_eq!(
            pkt,
            ClientPacket::NewConnection {
                version: 1,
                team_id: 0,
                player_index: 1,
                match_id: "match1".into(),
                key: "key1".into(),
                env_id: "lan".into(),
            }
        );

        let mut inp = Vec::new();
        inp.push(ClientMsgType::Input as u8);
        inp.extend_from_slice(&8u32.to_le_bytes());
        inp.extend_from_slice(&10u32.to_le_bytes()); // start_frame
        inp.extend_from_slice(&11u32.to_le_bytes()); // client_frame
        inp.push(2); // num_frames
        inp.push(1); // num_checksums
        inp.extend_from_slice(&0x1122_3344u32.to_le_bytes());
        inp.extend_from_slice(&0x5566_7788u32.to_le_bytes());
        inp.extend_from_slice(&0xDEAD_BEEFu32.to_le_bytes());

        let (seq2, pkt2) = parse_client_packet(&inp).expect("parse input");
        assert_eq!(seq2, 8);
        assert_eq!(
            pkt2,
            ClientPacket::Input {
                start_frame: 10,
                client_frame: 11,
                inputs: vec![0x1122_3344, 0x5566_7788],
                checksums: vec![0xDEAD_BEEF],
            }
        );
    }

    #[test]
    fn encodes_server_packets_with_expected_lengths() {
        let reply = encode_new_connection_reply(1, 1, 2, 0, MATCH_DURATION_FRAMES);
        assert_eq!(reply.len(), 5 + 9);
        assert_eq!(reply[0], ServerMsgType::NewConnectionReply as u8);

        let pi = encode_player_input(2, 2, &[10, 10], &[vec![1, 2], vec![3]], 10);
        assert_eq!(pi[0], ServerMsgType::PlayerInput as u8);
        assert_eq!(pi[5], 2);
        // 5 header + 1 num_players + 2*4 start_frames + 2*1 num_frames + 14 footer + 3*4 inputs
        assert_eq!(pi.len(), 5 + 1 + 8 + 2 + 14 + 12);
    }

    #[test]
    fn rejects_truncated_packets() {
        // Truncated NewConnection (missing env_id bytes).
        let mut short_conn = vec![ClientMsgType::NewConnection as u8];
        short_conn.extend_from_slice(&1u32.to_le_bytes());
        short_conn.extend_from_slice(&[0u8; 6 + 25 + 45 + 10]);
        assert!(parse_client_packet(&short_conn).is_none());

        // Truncated Input claiming 2 frames but supplying only 1.
        let mut short_inp = vec![ClientMsgType::Input as u8];
        short_inp.extend_from_slice(&2u32.to_le_bytes());
        short_inp.extend_from_slice(&0u32.to_le_bytes());
        short_inp.extend_from_slice(&0u32.to_le_bytes());
        short_inp.push(2);
        short_inp.push(0);
        short_inp.extend_from_slice(&0x1234u32.to_le_bytes());
        assert!(parse_client_packet(&short_inp).is_none());

        // Truncated PlayerInputAck missing server_seq.
        let mut short_ack = vec![ClientMsgType::PlayerInputAck as u8];
        short_ack.extend_from_slice(&3u32.to_le_bytes());
        short_ack.push(1);
        short_ack.extend_from_slice(&5u32.to_le_bytes());
        assert!(parse_client_packet(&short_ack).is_none());
    }

    #[test]
    fn evict_idle_matches_preserves_live_and_cleans_expired() {
        let mut st = RollbackState::default();
        let base = Instant::now();
        let live_addr = SocketAddr::from(([127, 0, 0, 1], 40001));
        let stale_addr = SocketAddr::from(([127, 0, 0, 1], 40002));

        // Empty map stays None without panicking.
        evict_idle_matches_at(&mut st, base);
        assert!(st.next_expire.is_none());

        st.matches.insert(
            "live".to_string(),
            RollbackMatch {
                expected_players: 2,
                expected_key: None,
                started: false,
                server_seq: 0,
                last_activity: base,
                players: Vec::new(),
            },
        );
        st.addr_to_match.insert(live_addr, "live".to_string());
        st.note_activity(base);
        let live_exp = base + MATCH_IDLE_TTL;
        assert_eq!(st.next_expire, Some(live_exp));

        // Unexpired fast-path: just before deadline keeps entry and cached next_expire.
        evict_idle_matches_at(&mut st, base + MATCH_IDLE_TTL - Duration::from_millis(1));
        assert_eq!(st.matches.len(), 1);
        assert_eq!(st.next_expire, Some(live_exp));

        // Exact boundary expiry (now == last_activity + MATCH_IDLE_TTL): evicts entry.
        evict_idle_matches_at(&mut st, live_exp);
        assert!(st.matches.is_empty());
        assert!(st.addr_to_match.is_empty());
        assert!(st.next_expire.is_none());

        // Partial expiry advances next_expire to the earliest surviving match.
        let t1 = base + Duration::from_secs(10);
        let t2 = base + Duration::from_secs(50);
        st.matches.insert(
            "stale".to_string(),
            RollbackMatch {
                expected_players: 2,
                expected_key: None,
                started: false,
                server_seq: 0,
                last_activity: t1,
                players: Vec::new(),
            },
        );
        st.addr_to_match.insert(stale_addr, "stale".to_string());
        st.note_activity(t1);
        st.matches.insert(
            "live".to_string(),
            RollbackMatch {
                expected_players: 2,
                expected_key: None,
                started: false,
                server_seq: 0,
                last_activity: t2,
                players: Vec::new(),
            },
        );
        st.addr_to_match.insert(live_addr, "live".to_string());
        st.note_activity(t2);
        assert_eq!(st.next_expire, Some(t1 + MATCH_IDLE_TTL));

        evict_idle_matches_at(&mut st, t1 + MATCH_IDLE_TTL);
        assert_eq!(st.matches.len(), 1);
        assert!(st.matches.contains_key("live"));
        assert!(!st.matches.contains_key("stale"));
        assert!(!st.addr_to_match.contains_key(&stale_addr));
        assert_eq!(st.next_expire, Some(t2 + MATCH_IDLE_TTL));

        // Refresh-before-expiry: old deadline sweeps safely and advances next_expire.
        let refreshed = t2 + Duration::from_secs(40);
        if let Some(m) = st.matches.get_mut("live") {
            m.last_activity = refreshed;
        }
        st.note_activity(refreshed);
        assert_eq!(st.next_expire, Some(t2 + MATCH_IDLE_TTL));

        evict_idle_matches_at(&mut st, t2 + MATCH_IDLE_TTL);
        assert_eq!(st.matches.len(), 1);
        assert!(st.matches.contains_key("live"));
        assert_eq!(st.next_expire, Some(refreshed + MATCH_IDLE_TTL));
    }

    #[test]
    fn register_match_keeps_existing_entry_without_overwrite() {
        let id = "r114-idempotent-match";
        register_match(id, 3, Some("key-1"));
        register_match(id, 1, Some("key-2"));
        let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.rollback");
        assert_eq!(st.matches.get(id).map(|m| m.expected_players), Some(3));
        assert_eq!(
            st.matches.get(id).and_then(|m| m.expected_key.as_deref()),
            Some("key-1")
        );
        st.matches.remove(id);
    }
}
