//! Photon Quantum deterministic simulation plugin (`DeterministicPlugin`, protocol 1.2.x).
//!
//! Quantum is a deterministic rollback-lockstep engine: the server does not simulate
//! game state. It assigns player slots (`Join` -> `Joined`), collects `SessionConfig`
//! and `RuntimeConfig` from the first client, broadcasts `SimulationStart`, multiplexes
//! per-tick player inputs (`event 102`/`103`) into verified tick input sets, and sends
//! periodic `ClockCorrect` packets so all clients stay synchronized.
//!
//! Event codes (client <-> actor 0):
//! - `100` (`PROTOCOL_EVENT`): reliable protocol messages (`Serializer`: `u8` id + body).
//! - `101` (`SIMULATION_EVENT`): reliable simulation messages (same `Serializer` framing).
//! - `102` (`INPUT_EVENT`): unreliable packed `DeterministicTickInput` stream.
//! - `103` (`VERIFIED_INPUT_EVENT`): reliable packed verified `DeterministicTickInput` stream.

use std::collections::{BTreeMap, HashMap};

pub const PROTOCOL_EVENT: u8 = 100;
pub const SIMULATION_EVENT: u8 = 101;
pub const INPUT_EVENT: u8 = 102;
pub const VERIFIED_INPUT_EVENT: u8 = 103;

const MSG_JOIN: u8 = 1;
const MSG_JOINED: u8 = 2;
const MSG_SESSION_CONFIG: u8 = 3;
const MSG_RUNTIME_CONFIG: u8 = 4;
const MSG_SIMULATION_START: u8 = 5;
const MSG_SIMULATION_STOP: u8 = 6;
const MSG_CLOCK_CORRECT: u8 = 7;
const MSG_TICK_CHECKSUM: u8 = 8;
const MSG_TICK_CHECKSUM_ERROR: u8 = 9;
const MSG_RTT_UPDATE: u8 = 10;
const MSG_SET_PLAYER_DATA: u8 = 11;
const MSG_DISCONNECT: u8 = 12;
const MSG_FRAME_SNAPSHOT: u8 = 13;

pub const FLAG_REPEATABLE: u8 = 0x01;
pub const FLAG_PLAYER_NOT_PRESENT: u8 = 0x02;
pub const FLAG_REPLACED_BY_SERVER: u8 = 0x04;

const MAX_STR_BYTES: usize = 4096;
const MAX_BLOB_BYTES: usize = 256 * 1024;
const MAX_SLOTS: usize = 64;
const MAX_MSGS_PER_PACKET: usize = 64;
const MAX_INPUTS_PER_PACKET: usize = 128;
const MAX_BUFFERED_TICKS: usize = 512;

/// Event to emit from actor 0 to a room actor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutEvent {
    pub to: i32,
    pub code: u8,
    pub reliable: bool,
    pub payload: Vec<u8>,
}

pub type Out = Vec<OutEvent>;

pub fn is_plugin_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("quantum") || lower.contains("deterministic")
}

/// LSB-first bit reader matching `Photon.Deterministic.BitStream`.
struct BitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
    bit_len: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            bit_pos: 0,
            bit_len: data.len().saturating_mul(8),
        }
    }

    fn remaining(&self) -> usize {
        self.bit_len.saturating_sub(self.bit_pos)
    }

    fn read_bits(&mut self, count: usize) -> Option<u64> {
        if count > 64 || self.remaining() < count {
            return None;
        }
        let mut val = 0u64;
        for i in 0..count {
            let idx = self.bit_pos + i;
            let bit = ((self.data[idx / 8] >> (idx % 8)) & 1) as u64;
            val |= bit << i;
        }
        self.bit_pos += count;
        Some(val)
    }

    fn read_bool(&mut self) -> Option<bool> {
        self.read_bits(1).map(|v| v != 0)
    }

    fn read_u8(&mut self) -> Option<u8> {
        self.read_bits(8).map(|v| v as u8)
    }

    fn read_u16(&mut self) -> Option<u16> {
        self.read_bits(16).map(|v| v as u16)
    }

    fn read_u32(&mut self) -> Option<u32> {
        self.read_bits(32).map(|v| v as u32)
    }

    fn read_i32(&mut self) -> Option<i32> {
        self.read_u32().map(|v| v as i32)
    }

    fn read_u64(&mut self) -> Option<u64> {
        let lo = self.read_u32()? as u64;
        let hi = self.read_u32()? as u64;
        Some(lo | (hi << 32))
    }

    fn read_f64(&mut self) -> Option<f64> {
        let mut bytes = [0u8; 8];
        for b in &mut bytes {
            *b = self.read_u8()?;
        }
        Some(f64::from_le_bytes(bytes))
    }

    /// `BitStream.Serialize(ref string)`: 1-bit `is_null` (`1` = null), `u16` byte len, UTF-8 bytes.
    fn read_string(&mut self) -> Option<Option<String>> {
        let is_null = self.read_bool()?;
        if is_null {
            return Some(None);
        }
        let len = self.read_u16()? as usize;
        if len > MAX_STR_BYTES || self.remaining() < len.saturating_mul(8) {
            return None;
        }
        let mut buf = Vec::with_capacity(len);
        for _ in 0..len {
            buf.push(self.read_u8()?);
        }
        Some(Some(String::from_utf8_lossy(&buf).into_owned()))
    }

    /// `BitStream.Serialize(ref byte[])`: 1-bit `has_value` (`1` = present), `u16` len, bytes.
    fn read_bytes(&mut self) -> Option<Option<Vec<u8>>> {
        let has_value = self.read_bool()?;
        if !has_value {
            return Some(None);
        }
        let len = self.read_u16()? as usize;
        if len > MAX_BLOB_BYTES || self.remaining() < len.saturating_mul(8) {
            return None;
        }
        let mut buf = Vec::with_capacity(len);
        for _ in 0..len {
            buf.push(self.read_u8()?);
        }
        Some(Some(buf))
    }

    /// Captures `bit_count` bits from `self.bit_pos` into a byte-aligned buffer without advancing.
    fn peek_bits_slice(&self, start_bit: usize, bit_count: usize) -> Option<(Vec<u8>, usize)> {
        if start_bit.saturating_add(bit_count) > self.bit_len {
            return None;
        }
        let mut w = BitWriter::new();
        for i in 0..bit_count {
            let idx = start_bit + i;
            let bit = (self.data[idx / 8] >> (idx % 8)) & 1;
            w.write_bool(bit != 0);
        }
        Some((w.buf, w.bit_len))
    }
}

/// LSB-first bit writer matching `Photon.Deterministic.BitStream`.
struct BitWriter {
    buf: Vec<u8>,
    bit_len: usize,
}

impl BitWriter {
    fn new() -> Self {
        Self {
            buf: Vec::new(),
            bit_len: 0,
        }
    }

    fn write_bits(&mut self, val: u64, count: usize) {
        for i in 0..count {
            let bit = ((val >> i) & 1) as u8;
            let byte_idx = self.bit_len / 8;
            let bit_idx = self.bit_len % 8;
            if byte_idx >= self.buf.len() {
                self.buf.push(0);
            }
            if bit != 0 {
                self.buf[byte_idx] |= 1u8 << bit_idx;
            }
            self.bit_len += 1;
        }
    }

    fn write_bool(&mut self, v: bool) {
        self.write_bits(u64::from(v), 1);
    }

    fn write_u8(&mut self, v: u8) {
        self.write_bits(u64::from(v), 8);
    }

    fn write_u16(&mut self, v: u16) {
        self.write_bits(u64::from(v), 16);
    }

    fn write_u32(&mut self, v: u32) {
        self.write_bits(u64::from(v), 32);
    }

    fn write_i32(&mut self, v: i32) {
        self.write_u32(v as u32);
    }

    fn write_f64(&mut self, v: f64) {
        for b in v.to_le_bytes() {
            self.write_u8(b);
        }
    }

    fn write_bytes(&mut self, data: Option<&[u8]>) {
        match data {
            None => self.write_bool(false),
            Some(bytes) => {
                self.write_bool(true);
                let len = bytes.len().min(u16::MAX as usize);
                self.write_u16(len as u16);
                for &b in &bytes[..len] {
                    self.write_u8(b);
                }
            }
        }
    }

    fn write_i32s(&mut self, vals: Option<&[i32]>) {
        match vals {
            None => self.write_bool(false),
            Some(slice) => {
                self.write_bool(true);
                let len = slice.len().min(u16::MAX as usize);
                self.write_u16(len as u16);
                for &v in &slice[..len] {
                    self.write_i32(v);
                }
            }
        }
    }

    fn write_raw_bits(&mut self, bits: &[u8], bit_len: usize) {
        let clamped = bit_len.min(bits.len().saturating_mul(8));
        for idx in 0..clamped {
            let b = (bits[idx / 8] >> (idx % 8)) & 1;
            self.write_bool(b != 0);
        }
    }

    fn finish(self) -> Vec<u8> {
        self.buf
    }
}

/// Decoded `Photon.Deterministic.DeterministicTickInput`.
/// Wire order: `PlayerIndex` (8 bits), `Tick` (32 bits), `Data` (`byte[]`), `Rpc` (`byte[]`), `Flags` (8 bits).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TickInput {
    pub tick: i32,
    pub player_index: i32,
    pub rpc: Option<Vec<u8>>,
    pub data: Option<Vec<u8>>,
    pub flags: u8,
}

impl TickInput {
    fn read(r: &mut BitReader<'_>) -> Option<Self> {
        let player_index = i32::from(r.read_u8()?);
        let tick = r.read_i32()?;
        let data = r.read_bytes()?;
        let rpc = r.read_bytes()?;
        let flags = r.read_u8()?;
        Some(Self {
            tick,
            player_index,
            rpc,
            data,
            flags,
        })
    }

    fn write(&self, w: &mut BitWriter) {
        w.write_u8(self.player_index.clamp(0, 255) as u8);
        w.write_i32(self.tick);
        w.write_bytes(self.data.as_deref());
        w.write_bytes(self.rpc.as_deref());
        w.write_u8(self.flags);
    }
}

pub fn decode_inputs(bytes: &[u8]) -> Vec<TickInput> {
    let mut r = BitReader::new(bytes);
    let mut out = Vec::new();
    while r.remaining() >= 48 && out.len() < MAX_INPUTS_PER_PACKET {
        let Some(inp) = TickInput::read(&mut r) else {
            break;
        };
        out.push(inp);
    }
    out
}

pub fn encode_inputs(inputs: &[TickInput]) -> Vec<u8> {
    let mut w = BitWriter::new();
    for inp in inputs {
        inp.write(&mut w);
    }
    w.finish()
}

/// Result of probing an event 100 payload on a room with no plugin attached yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Probe {
    /// Confirmed Quantum 1.2.x `Join` message (supported).
    SupportedJoin { version: String },
    /// Looks like a Quantum `Join`/`StartRequest` with an unsupported protocol version.
    UnsupportedVersion { version: String },
    /// Not a Quantum `Join` packet.
    NotQuantum,
}

/// Inspects an event 100 payload to see whether it is a Quantum `Join` packet.
pub fn probe_event_100(bytes: &[u8]) -> Probe {
    let mut r = BitReader::new(bytes);
    let Some(msg_id) = r.read_u8() else {
        return Probe::NotQuantum;
    };
    if msg_id != MSG_JOIN {
        return Probe::NotQuantum;
    }
    let Some(Some(id)) = r.read_string() else {
        return Probe::NotQuantum;
    };
    let Some(Some(version)) = r.read_string() else {
        return Probe::NotQuantum;
    };
    if id.is_empty() || version.is_empty() {
        return Probe::NotQuantum;
    }
    // Quantum protocol versions are dotted numeric strings such as "1.2.2.0".
    let looks_semver =
        version.contains('.') && version.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    if !looks_semver {
        return Probe::NotQuantum;
    }
    if version.starts_with("1.2.") {
        // Verify trailing PlayerCount i32 is present.
        if r.read_i32().is_some() {
            return Probe::SupportedJoin { version };
        }
        return Probe::NotQuantum;
    }
    Probe::UnsupportedVersion { version }
}

/// Timing parameters extracted from `DeterministicSessionConfig` (with safe defaults).
#[derive(Debug, Clone)]
struct SessionTiming {
    player_count: i32,
    update_fps: i32,
    input_hard_tolerance: i32,
    time_correction_rate: i32,
}

impl Default for SessionTiming {
    fn default() -> Self {
        Self {
            player_count: 2,
            update_fps: 60,
            input_hard_tolerance: 8,
            time_correction_rate: 4,
        }
    }
}

/// Parses `DeterministicSessionConfig` for Quantum 1.2.x, advancing `r` by its exact
/// bit length and returning both the parsed timing parameters and the verbatim raw bits
/// so `SimulationStart` can echo the config bit-for-bit.
fn read_session_config(
    r: &mut BitReader<'_>,
    protocol_version: &str,
) -> Option<(SessionTiming, Option<(Vec<u8>, usize)>)> {
    let start_bit = r.bit_pos;
    let is_null = r.read_bool()?;
    if is_null {
        return Some((SessionTiming::default(), None));
    }
    let is_120 = protocol_version == "1.2.0" || protocol_version.starts_with("1.2.0.");
    let is_121 = protocol_version == "1.2.1" || protocol_version.starts_with("1.2.1.");

    let mut timing = SessionTiming::default();
    let player_count = r.read_i32()?;
    if (1..=MAX_SLOTS as i32).contains(&player_count) {
        timing.player_count = player_count;
    }
    let _bw_input_delay = r.read_i32()?;
    let _b1 = r.read_bool()?;
    let _b2 = r.read_bool()?;
    let _b3 = r.read_bool()?;
    if is_120 {
        // Legacy float `_BW_COMPAT_RttBias` (4 bytes).
        let _f = r.read_u32()?;
    }
    let _b4 = r.read_bool()?;
    let _b5 = r.read_bool()?;
    if is_120 {
        let _legacy_delay = r.read_i32()?;
    } else {
        let _input_delay_min = r.read_i32()?;
        let _input_delay_max = r.read_i32()?;
        let _input_delay_ping_start = r.read_i32()?;
    }
    let update_fps = r.read_i32()?;
    if (1..=240).contains(&update_fps) {
        timing.update_fps = update_fps;
    }
    let _checksum_interval = r.read_i32()?;
    let _rollback_window = r.read_i32()?;
    let _input_packing = r.read_i32()?;
    let input_hard_tol = r.read_i32()?;
    if (1..=120).contains(&input_hard_tol) {
        timing.input_hard_tolerance = input_hard_tol;
    }
    if is_120 {
        let _bw_soft_tol = r.read_i32()?;
    }
    let _input_redundancy_stagger = r.read_i32()?;
    let _input_repeat_max_dist = r.read_i32()?;
    let _session_start_timeout = r.read_i32()?;
    let time_corr_rate = r.read_i32()?;
    if (1..=60).contains(&time_corr_rate) {
        timing.time_correction_rate = time_corr_rate;
    }
    let _min_time_corr_frames = r.read_i32()?;
    let _min_offset_corr_diff = r.read_i32()?;
    let _time_scale_min = r.read_i32()?;
    let _time_scale_ping_min = r.read_i32()?;
    let _time_scale_ping_max = r.read_i32()?;
    if !is_120 && !is_121 {
        let _extra_flag = r.read_bool()?;
    }

    let bit_len = r.bit_pos.saturating_sub(start_bit);
    let raw = r.peek_bits_slice(start_bit, bit_len)?;
    Some((timing, Some(raw)))
}

#[derive(Debug, Clone)]
struct PeerState {
    slots: Vec<i32>,
    started: bool,
    rtt: u32,
}

/// Per-room Photon Quantum 1.2.x deterministic simulation plugin.
pub struct Plugin {
    protocol_version: String,
    peers: BTreeMap<i32, PeerState>,
    next_slot: i32,
    config_requested_from: Option<i32>,
    session_config_raw: Option<(Vec<u8>, usize)>,
    runtime_config: Option<Vec<u8>>,
    timing: SessionTiming,
    player_data: BTreeMap<i32, Option<Vec<u8>>>,
    sim_start_ms: Option<i64>,
    next_verified_tick: i32,
    last_clock_ms: i64,
    /// Pending client inputs indexed by tick -> (player_index -> TickInput).
    pending_inputs: BTreeMap<i32, BTreeMap<i32, TickInput>>,
    /// Last received repeatable input per player slot (used on timeout / missing input).
    last_repeatable: HashMap<i32, TickInput>,
    /// Last checksum per tick -> (actor -> checksum) for desync diagnostics.
    checksums: BTreeMap<i32, HashMap<i32, u64>>,
}

impl Plugin {
    pub fn new() -> Self {
        Self {
            protocol_version: String::new(),
            peers: BTreeMap::new(),
            next_slot: 0,
            config_requested_from: None,
            session_config_raw: None,
            runtime_config: None,
            timing: SessionTiming::default(),
            player_data: BTreeMap::new(),
            sim_start_ms: None,
            next_verified_tick: 1,
            last_clock_ms: 0,
            pending_inputs: BTreeMap::new(),
            last_repeatable: HashMap::new(),
            checksums: BTreeMap::new(),
        }
    }

    pub fn handle(
        &mut self,
        sender: i32,
        code: u8,
        bytes: &[u8],
        now: i64,
        log: &mut Vec<String>,
    ) -> Out {
        match code {
            PROTOCOL_EVENT | SIMULATION_EVENT => {
                self.handle_protocol(sender, code, bytes, now, log)
            }
            INPUT_EVENT | VERIFIED_INPUT_EVENT => self.handle_inputs(sender, bytes, now),
            _ => Vec::new(),
        }
    }

    pub fn left(&mut self, actor: i32, log: &mut Vec<String>) -> Out {
        if let Some(peer) = self.peers.remove(&actor) {
            for slot in &peer.slots {
                self.last_repeatable.remove(slot);
            }
            log.push(format!(
                "photon quantum: actor {actor} left (slots {:?}, {} peers remaining)",
                peer.slots,
                self.peers.len()
            ));
        }
        let mut out = Vec::new();
        if self.config_requested_from == Some(actor) {
            self.config_requested_from = None;
            if self.sim_start_ms.is_none()
                && (self.session_config_raw.is_none() || self.runtime_config.is_none())
                && let Some(next_actor) = self.peers.keys().next().copied()
            {
                self.config_requested_from = Some(next_actor);
                if self.session_config_raw.is_none() {
                    out.push(OutEvent {
                        to: next_actor,
                        code: PROTOCOL_EVENT,
                        reliable: true,
                        payload: encode_session_config_request(),
                    });
                }
                if self.runtime_config.is_none() {
                    out.push(OutEvent {
                        to: next_actor,
                        code: PROTOCOL_EVENT,
                        reliable: true,
                        payload: encode_runtime_config_request(),
                    });
                }
            }
        }
        out
    }

    pub fn next_tick(&self, now: i64) -> Option<i64> {
        self.sim_start_ms?;
        let tick_ms = (1000 / self.timing.update_fps.max(1)).max(4) as i64;
        Some(now + tick_ms)
    }

    pub fn tick(&mut self, now: i64, _log: &mut Vec<String>) -> Out {
        let Some(start_ms) = self.sim_start_ms else {
            return Vec::new();
        };
        if self.peers.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let elapsed_ms = now.saturating_sub(start_ms).max(0);
        let fps = i64::from(self.timing.update_fps.max(1));
        let target_tick = ((elapsed_ms * fps) / 1000) as i32;

        // Flush ticks that have all active players' inputs OR have hit the hard tolerance deadline.
        let mut flushed = 0usize;
        while flushed < 16 {
            let tick = self.next_verified_tick;
            let all_ready = self.all_active_inputs_ready(tick);
            let expired = target_tick >= tick + self.timing.input_hard_tolerance.max(1);
            if !all_ready && !expired {
                break;
            }
            self.emit_verified_tick(tick, &mut out);
            self.next_verified_tick = tick.saturating_add(1);
            flushed += 1;
        }

        // Periodic ClockCorrect.
        let clock_interval_ms = (1000 / self.timing.time_correction_rate.max(1)).max(50) as i64;
        if now.saturating_sub(self.last_clock_ms) >= clock_interval_ms {
            self.last_clock_ms = now;
            let server_secs = elapsed_ms as f64 / 1000.0;
            let payload = encode_clock_correct(server_secs, 1.0);
            for &actor in self.peers.keys() {
                if self.peers.get(&actor).is_some_and(|p| p.started) {
                    out.push(OutEvent {
                        to: actor,
                        code: PROTOCOL_EVENT,
                        reliable: true,
                        payload: payload.clone(),
                    });
                }
            }
        }
        out
    }

    fn handle_protocol(
        &mut self,
        sender: i32,
        event_code: u8,
        bytes: &[u8],
        now: i64,
        log: &mut Vec<String>,
    ) -> Out {
        let mut out = Vec::new();
        let mut r = BitReader::new(bytes);
        let mut count = 0usize;
        while r.remaining() >= 8 && count < MAX_MSGS_PER_PACKET {
            let Some(msg_id) = r.read_u8() else {
                break;
            };
            count += 1;
            match msg_id {
                MSG_JOIN => {
                    let Some(id) = r.read_string() else { break };
                    let Some(ver) = r.read_string() else { break };
                    let Some(req_players) = r.read_i32() else {
                        break;
                    };
                    let ver_str = ver.unwrap_or_default();
                    if self.protocol_version.is_empty() {
                        self.protocol_version = ver_str.clone();
                    }
                    let req_count = req_players.clamp(1, MAX_SLOTS as i32);
                    let slots = if let Some(existing) = self.peers.get(&sender) {
                        existing.slots.clone()
                    } else if self.next_slot.saturating_add(req_count) > MAX_SLOTS as i32 {
                        log.push(format!(
                            "photon quantum: rejecting actor {sender} join (requested {req_count} slots, next_slot={}, max={MAX_SLOTS})",
                            self.next_slot
                        ));
                        out.push(OutEvent {
                            to: sender,
                            code: PROTOCOL_EVENT,
                            reliable: true,
                            payload: encode_joined(false, &[]),
                        });
                        continue;
                    } else {
                        let mut assigned = Vec::with_capacity(req_count as usize);
                        for _ in 0..req_count {
                            assigned.push(self.next_slot);
                            self.next_slot = self.next_slot.saturating_add(1);
                        }
                        self.peers.insert(
                            sender,
                            PeerState {
                                slots: assigned.clone(),
                                started: false,
                                rtt: 0,
                            },
                        );
                        assigned
                    };
                    log.push(format!(
                        "photon quantum: actor {sender} joined (id={}, ver={}, slots={slots:?})",
                        id.as_deref().unwrap_or(""),
                        ver_str
                    ));

                    // Reply with Joined(Confirmed=true, PlayerSlots).
                    out.push(OutEvent {
                        to: sender,
                        code: PROTOCOL_EVENT,
                        reliable: true,
                        payload: encode_joined(true, &slots),
                    });

                    // If simulation already started, send SimulationStart + cached player data right away.
                    if let Some(start_ms) = self.sim_start_ms {
                        let elapsed = now.saturating_sub(start_ms).max(0) as f64 / 1000.0;
                        self.send_sim_start(sender, elapsed, &mut out);
                        for (&idx, data) in &self.player_data {
                            out.push(OutEvent {
                                to: sender,
                                code: SIMULATION_EVENT,
                                reliable: true,
                                payload: encode_set_player_data(idx, data.as_deref()),
                            });
                        }
                    } else if self.config_requested_from.is_none() {
                        // Ask the first client for SessionConfig + RuntimeConfig.
                        self.config_requested_from = Some(sender);
                        if self.session_config_raw.is_none() {
                            out.push(OutEvent {
                                to: sender,
                                code: PROTOCOL_EVENT,
                                reliable: true,
                                payload: encode_session_config_request(),
                            });
                        }
                        if self.runtime_config.is_none() {
                            out.push(OutEvent {
                                to: sender,
                                code: PROTOCOL_EVENT,
                                reliable: true,
                                payload: encode_runtime_config_request(),
                            });
                        }
                    }
                }
                MSG_SESSION_CONFIG => {
                    let Some(requested) = r.read_bool() else {
                        break;
                    };
                    let Some((timing, raw_opt)) =
                        read_session_config(&mut r, &self.protocol_version)
                    else {
                        break;
                    };
                    if !requested && let Some((raw_bits, bit_len)) = raw_opt {
                        self.timing = timing;
                        log.push(format!(
                            "photon quantum: received SessionConfig from actor {sender} ({bit_len} bits, players={}, fps={}, hard_tol={})",
                            self.timing.player_count,
                            self.timing.update_fps,
                            self.timing.input_hard_tolerance,
                        ));
                        self.session_config_raw = Some((raw_bits, bit_len));
                        self.maybe_start_simulation(now, log, &mut out);
                    }
                }
                MSG_RUNTIME_CONFIG => {
                    let Some(requested) = r.read_bool() else {
                        break;
                    };
                    let Some(cfg) = r.read_bytes() else { break };
                    if !requested {
                        let len = cfg.as_ref().map_or(0, Vec::len);
                        log.push(format!(
                            "photon quantum: received RuntimeConfig from actor {sender} ({len} bytes)"
                        ));
                        self.runtime_config = Some(cfg.unwrap_or_default());
                        self.maybe_start_simulation(now, log, &mut out);
                    }
                }
                MSG_SET_PLAYER_DATA => {
                    let Some(index) = r.read_i32() else { break };
                    let Some(data) = r.read_bytes() else { break };
                    if !(0..MAX_SLOTS as i32).contains(&index) {
                        continue;
                    }
                    log.push(format!(
                        "photon quantum: SetPlayerData from actor {sender} index={index} ({} bytes)",
                        data.as_ref().map_or(0, Vec::len)
                    ));
                    self.player_data.insert(index, data.clone());
                    let payload = encode_set_player_data(index, data.as_deref());
                    for &actor in self.peers.keys() {
                        out.push(OutEvent {
                            to: actor,
                            code: event_code,
                            reliable: true,
                            payload: payload.clone(),
                        });
                    }
                }
                MSG_RTT_UPDATE => {
                    let Some(rtt) = r.read_u32() else { break };
                    if let Some(peer) = self.peers.get_mut(&sender) {
                        peer.rtt = rtt;
                    }
                }
                MSG_TICK_CHECKSUM => {
                    let Some(tick) = r.read_i32() else { break };
                    let Some(checksum) = r.read_u64() else { break };
                    let entry = self.checksums.entry(tick).or_default();
                    for (&other_actor, &other_sum) in entry.iter() {
                        if other_actor != sender && other_sum != checksum {
                            log.push(format!(
                                "photon quantum: checksum mismatch at tick {tick}: actor {sender}=0x{checksum:016x} vs actor {other_actor}=0x{other_sum:016x}"
                            ));
                        }
                    }
                    entry.insert(sender, checksum);
                    while self.checksums.len() > 64 {
                        if let Some((&oldest, _)) = self.checksums.iter().next() {
                            self.checksums.remove(&oldest);
                        } else {
                            break;
                        }
                    }
                }
                MSG_FRAME_SNAPSHOT => {
                    let Some(tick) = r.read_i32() else { break };
                    let Some(total_size) = r.read_i32() else {
                        break;
                    };
                    let Some(last) = r.read_bool() else { break };
                    let Some(data) = r.read_bytes() else { break };
                    let payload = encode_frame_snapshot(tick, total_size, last, data.as_deref());
                    for &actor in self.peers.keys() {
                        if actor != sender {
                            out.push(OutEvent {
                                to: actor,
                                code: PROTOCOL_EVENT,
                                reliable: true,
                                payload: payload.clone(),
                            });
                        }
                    }
                }
                MSG_CLOCK_CORRECT => {
                    let Some(_s) = r.read_f64() else { break };
                    let Some(_ts) = r.read_f64() else { break };
                }
                MSG_DISCONNECT => {
                    let Some(_reason) = r.read_string() else {
                        break;
                    };
                }
                MSG_SIMULATION_STOP => {
                    let Some(_frame) = r.read_i32() else { break };
                }
                MSG_JOINED | MSG_SIMULATION_START | MSG_TICK_CHECKSUM_ERROR => {
                    // Server-to-client messages; stop parsing this stream.
                    break;
                }
                other => {
                    log.push(format!(
                        "gap: photon quantum unknown protocol message {other} from actor {sender} (event {event_code})"
                    ));
                    break;
                }
            }
        }
        out
    }

    fn handle_inputs(&mut self, sender: i32, bytes: &[u8], now: i64) -> Out {
        let Some(peer) = self.peers.get(&sender) else {
            return Vec::new();
        };
        let owned_slots = peer.slots.clone();
        let inputs = decode_inputs(bytes);
        for mut inp in inputs {
            if !owned_slots.contains(&inp.player_index) {
                continue;
            }
            if inp.tick < self.next_verified_tick {
                continue;
            }
            if inp.tick
                > self
                    .next_verified_tick
                    .saturating_add(MAX_BUFFERED_TICKS as i32)
            {
                continue;
            }
            inp.flags &= !(FLAG_REPLACED_BY_SERVER | FLAG_PLAYER_NOT_PRESENT);
            if inp.flags & FLAG_REPEATABLE != 0 {
                let newer = self
                    .last_repeatable
                    .get(&inp.player_index)
                    .is_none_or(|prev| inp.tick >= prev.tick);
                if newer {
                    self.last_repeatable.insert(inp.player_index, inp.clone());
                }
            }
            self.pending_inputs
                .entry(inp.tick)
                .or_default()
                .insert(inp.player_index, inp);
        }

        // Eagerly flush verified ticks when all active players have reported.
        let mut out = Vec::new();
        if self.sim_start_ms.is_some() {
            let mut flushed = 0usize;
            while flushed < 8 && self.all_active_inputs_ready(self.next_verified_tick) {
                let tick = self.next_verified_tick;
                self.emit_verified_tick(tick, &mut out);
                self.next_verified_tick = tick.saturating_add(1);
                flushed += 1;
            }
            if flushed > 0 && self.last_clock_ms == 0 {
                self.last_clock_ms = now;
            }
        }
        out
    }

    fn maybe_start_simulation(&mut self, now: i64, log: &mut Vec<String>, out: &mut Out) {
        if self.sim_start_ms.is_some() {
            return;
        }
        if self.session_config_raw.is_none() || self.runtime_config.is_none() {
            return;
        }
        self.sim_start_ms = Some(now);
        self.last_clock_ms = now;
        self.next_verified_tick = 1;
        let actors: Vec<i32> = self.peers.keys().copied().collect();
        log.push(format!(
            "photon quantum: starting simulation for {} peer(s)",
            actors.len()
        ));
        for actor in actors {
            self.send_sim_start(actor, 0.0, out);
        }
    }

    fn send_sim_start(&mut self, actor: i32, server_time: f64, out: &mut Out) {
        let payload = encode_simulation_start(
            false,
            server_time,
            self.runtime_config.as_deref(),
            self.session_config_raw
                .as_ref()
                .map(|(b, n)| (b.as_slice(), *n)),
        );
        if let Some(peer) = self.peers.get_mut(&actor) {
            peer.started = true;
        }
        out.push(OutEvent {
            to: actor,
            code: PROTOCOL_EVENT,
            reliable: true,
            payload,
        });
    }

    fn all_active_inputs_ready(&self, tick: i32) -> bool {
        let active_slots: Vec<i32> = self
            .peers
            .values()
            .filter(|p| p.started)
            .flat_map(|p| p.slots.iter().copied())
            .collect();
        if active_slots.is_empty() {
            return false;
        }
        let Some(map) = self.pending_inputs.get(&tick) else {
            return false;
        };
        active_slots.iter().all(|slot| map.contains_key(slot))
    }

    fn emit_verified_tick(&mut self, tick: i32, out: &mut Out) {
        let received = self.pending_inputs.remove(&tick).unwrap_or_default();
        let total_slots = self
            .timing
            .player_count
            .max(self.next_slot)
            .clamp(1, MAX_SLOTS as i32);
        let active_slots: Vec<i32> = self
            .peers
            .values()
            .filter(|p| p.started)
            .flat_map(|p| p.slots.iter().copied())
            .collect();

        let mut verified = Vec::with_capacity(total_slots as usize);
        for slot in 0..total_slots {
            if let Some(inp) = received.get(&slot) {
                verified.push(inp.clone());
            } else if active_slots.contains(&slot) {
                // Active player didn't arrive before hard tolerance: repeat last repeatable or send empty replaced input.
                if let Some(prev) = self.last_repeatable.get(&slot) {
                    verified.push(TickInput {
                        tick,
                        player_index: slot,
                        rpc: None,
                        data: prev.data.clone(),
                        flags: FLAG_REPLACED_BY_SERVER | FLAG_REPEATABLE,
                    });
                } else {
                    verified.push(TickInput {
                        tick,
                        player_index: slot,
                        rpc: None,
                        data: None,
                        flags: FLAG_REPLACED_BY_SERVER,
                    });
                }
            } else {
                verified.push(TickInput {
                    tick,
                    player_index: slot,
                    rpc: None,
                    data: None,
                    flags: FLAG_PLAYER_NOT_PRESENT | FLAG_REPLACED_BY_SERVER,
                });
            }
        }

        let payload = encode_inputs(&verified);
        for (&actor, peer) in &self.peers {
            if peer.started {
                out.push(OutEvent {
                    to: actor,
                    code: VERIFIED_INPUT_EVENT,
                    reliable: true,
                    payload: payload.clone(),
                });
            }
        }
    }
}

fn encode_joined(confirmed: bool, slots: &[i32]) -> Vec<u8> {
    let mut w = BitWriter::new();
    w.write_u8(MSG_JOINED);
    w.write_bool(confirmed);
    w.write_i32s(Some(slots));
    w.finish()
}

fn encode_session_config_request() -> Vec<u8> {
    let mut w = BitWriter::new();
    w.write_u8(MSG_SESSION_CONFIG);
    w.write_bool(true); // Requested = true
    w.write_bool(true); // Config is_null = true
    w.finish()
}

fn encode_runtime_config_request() -> Vec<u8> {
    let mut w = BitWriter::new();
    w.write_u8(MSG_RUNTIME_CONFIG);
    w.write_bool(true); // Requested = true
    w.write_bytes(None); // Config = null
    w.finish()
}

fn encode_simulation_start(
    reconnect: bool,
    server_time: f64,
    runtime_config: Option<&[u8]>,
    session_config_bits: Option<(&[u8], usize)>,
) -> Vec<u8> {
    let mut w = BitWriter::new();
    w.write_u8(MSG_SIMULATION_START);
    w.write_bool(reconnect);
    w.write_f64(server_time);
    w.write_bytes(runtime_config);
    match session_config_bits {
        Some((bits, bit_len)) => w.write_raw_bits(bits, bit_len),
        None => w.write_bool(true), // is_null = true
    }
    w.finish()
}

fn encode_clock_correct(server_seconds: f64, server_time_scale: f64) -> Vec<u8> {
    let mut w = BitWriter::new();
    w.write_u8(MSG_CLOCK_CORRECT);
    w.write_f64(server_seconds);
    w.write_f64(server_time_scale);
    w.finish()
}

fn encode_set_player_data(index: i32, data: Option<&[u8]>) -> Vec<u8> {
    let mut w = BitWriter::new();
    w.write_u8(MSG_SET_PLAYER_DATA);
    w.write_i32(index);
    w.write_bytes(data);
    w.finish()
}

fn encode_frame_snapshot(tick: i32, total_size: i32, last: bool, data: Option<&[u8]>) -> Vec<u8> {
    let mut w = BitWriter::new();
    w.write_u8(MSG_FRAME_SNAPSHOT);
    w.write_i32(tick);
    w.write_i32(total_size);
    w.write_bool(last);
    w.write_bytes(data);
    w.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_join(id: &str, version: &str, player_count: i32) -> Vec<u8> {
        let mut w = BitWriter::new();
        w.write_u8(MSG_JOIN);
        w.write_bool(false);
        w.write_u16(id.len() as u16);
        for b in id.as_bytes() {
            w.write_u8(*b);
        }
        w.write_bool(false);
        w.write_u16(version.len() as u16);
        for b in version.as_bytes() {
            w.write_u8(*b);
        }
        w.write_i32(player_count);
        w.finish()
    }

    #[test]
    fn probe_decodes_captured_v122_join_packet() {
        let raw: [u8; 53] = [
            0x01, 0x48, 0x00, 0xca, 0x60, 0x70, 0x64, 0x72, 0x70, 0x6e, 0x70, 0x5a, 0x72, 0x66,
            0x72, 0xca, 0x5a, 0x68, 0x68, 0x62, 0xc6, 0x5a, 0xc4, 0x60, 0x6a, 0xc4, 0x5a, 0x62,
            0x6c, 0xc2, 0xc2, 0x6a, 0xcc, 0xc4, 0x68, 0x64, 0x6a, 0x72, 0x68, 0x1c, 0x00, 0xc4,
            0xb8, 0xc8, 0xb8, 0xc8, 0xb8, 0xc0, 0x04, 0x00, 0x00, 0x00, 0x00,
        ];
        assert_eq!(
            probe_event_100(&raw),
            Probe::SupportedJoin {
                version: "1.2.2.0".to_string()
            }
        );
    }

    #[test]
    fn decode_inputs_parses_captured_v122_event_102_packet() {
        let raw: [u8; 43] = [
            0x00, 0x78, 0x00, 0x00, 0x00, 0x1b, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xe4, 0x01, 0x00, 0x00, 0x6c, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00,
        ];
        let inputs = decode_inputs(&raw);
        assert_eq!(inputs.len(), 2);
        assert_eq!(inputs[0].player_index, 0);
        assert_eq!(inputs[0].tick, 120);
        assert_eq!(inputs[0].data.as_ref().map(Vec::len), Some(13));
        assert_eq!(inputs[0].rpc, None);
        assert_eq!(inputs[0].flags, 0);
        assert_eq!(inputs[1].player_index, 0);
        assert_eq!(inputs[1].tick, 121);
        assert_eq!(inputs[1].data.as_ref().map(Vec::len), Some(13));
        assert_eq!(inputs[1].rpc, None);
        assert_eq!(inputs[1].flags, 0);
        // Round-trip must reproduce the exact captured wire bytes.
        assert_eq!(encode_inputs(&inputs), raw);
    }

    #[test]
    fn handshake_and_two_player_verified_ticks() {
        let mut p = Plugin::new();
        let mut log = Vec::new();

        // Actor 1 joins -> gets Joined([0]), SessionConfig(req), RuntimeConfig(req).
        let out = p.handle(
            1,
            PROTOCOL_EVENT,
            &encode_join("client-1", "1.2.2.0", 1),
            1000,
            &mut log,
        );
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].payload[0], MSG_JOINED);
        assert_eq!(out[1].payload[0], MSG_SESSION_CONFIG);
        assert_eq!(out[2].payload[0], MSG_RUNTIME_CONFIG);

        // Actor 2 joins before configs arrive -> gets Joined([1]) only.
        let out2 = p.handle(
            2,
            PROTOCOL_EVENT,
            &encode_join("client-2", "1.2.2.0", 1),
            1010,
            &mut log,
        );
        assert_eq!(out2.len(), 1);
        assert_eq!(out2[0].payload[0], MSG_JOINED);

        // Actor 1 sends SessionConfig (full 1.2.2.0 layout) + RuntimeConfig packed in one packet.
        let mut combined = BitWriter::new();
        combined.write_u8(MSG_SESSION_CONFIG);
        combined.write_bool(false); // Requested = false
        combined.write_bool(false); // is_null = false
        combined.write_i32(2); // PlayerCount = 2
        combined.write_i32(0); // _BW_COMPAT_InputDelay
        for _ in 0..5 {
            combined.write_bool(false); // 5 bool flags
        }
        for v in [
            0, 60, 100, // InputDelayMin, InputDelayMax, InputDelayPingStart
            60, 60, 60, 2,
            8, // UpdateFPS, ChecksumInterval, RollbackWindow, InputPacking, InputHardTolerance
            3, 10, 1, 4, 1, 1, 100, 100, 300, // stagger..TimeScalePingMax
        ] {
            combined.write_i32(v);
        }
        combined.write_bool(false); // 1.2.2+ flag
        combined.write_u8(MSG_RUNTIME_CONFIG);
        combined.write_bool(false);
        combined.write_bytes(Some(&[1, 2, 3, 4]));
        let out_rc = p.handle(1, PROTOCOL_EVENT, &combined.finish(), 1030, &mut log);
        assert_eq!(out_rc.len(), 2);
        assert_eq!(out_rc[0].to, 1);
        assert_eq!(out_rc[1].to, 2);
        assert_eq!(out_rc[0].payload[0], MSG_SIMULATION_START);

        // Both players submit tick 1 inputs -> immediately verified and broadcast to both.
        let inp1 = encode_inputs(&[TickInput {
            tick: 1,
            player_index: 0,
            rpc: None,
            data: Some(vec![0xaa, 0xbb]),
            flags: FLAG_REPEATABLE,
        }]);
        assert!(p.handle(1, INPUT_EVENT, &inp1, 1040, &mut log).is_empty());

        let inp2 = encode_inputs(&[TickInput {
            tick: 1,
            player_index: 1,
            rpc: None,
            data: Some(vec![0xcc, 0xdd]),
            flags: 0,
        }]);
        let verified = p.handle(2, INPUT_EVENT, &inp2, 1045, &mut log);
        assert_eq!(verified.len(), 2);
        assert_eq!(verified[0].code, VERIFIED_INPUT_EVENT);
        let decoded = decode_inputs(&verified[0].payload);
        assert_eq!(decoded.len(), 2);
        assert_eq!(decoded[0].data.as_deref(), Some(&[0xaa, 0xbb][..]));
        assert_eq!(decoded[1].data.as_deref(), Some(&[0xcc, 0xdd][..]));

        // Actor 2 leaves; actor 1 submits tick 2 -> verified immediately with slot 1 marked PlayerNotPresent.
        p.left(2, &mut log);
        let inp1_t2 = encode_inputs(&[TickInput {
            tick: 2,
            player_index: 0,
            rpc: None,
            data: Some(vec![0x11]),
            flags: 0,
        }]);
        let verified2 = p.handle(1, INPUT_EVENT, &inp1_t2, 1060, &mut log);
        assert_eq!(verified2.len(), 1);
        let decoded2 = decode_inputs(&verified2[0].payload);
        assert_eq!(decoded2.len(), 2);
        assert_ne!(decoded2[1].flags & FLAG_PLAYER_NOT_PRESENT, 0);
    }

    #[test]
    fn config_request_fails_over_when_first_peer_leaves() {
        let mut p = Plugin::new();
        let mut log = Vec::new();

        let out1 = p.handle(
            1,
            PROTOCOL_EVENT,
            &encode_join("c1", "1.2.2.0", 1),
            1000,
            &mut log,
        );
        assert_eq!(out1.len(), 3);

        let out2 = p.handle(
            2,
            PROTOCOL_EVENT,
            &encode_join("c2", "1.2.2.0", 1),
            1010,
            &mut log,
        );
        assert_eq!(out2.len(), 1);

        // Actor 1 disconnects before replying with configs -> actor 2 must be prompted.
        let failover = p.left(1, &mut log);
        assert_eq!(failover.len(), 2);
        assert_eq!(failover[0].to, 2);
        assert_eq!(failover[0].payload[0], MSG_SESSION_CONFIG);
        assert_eq!(failover[1].to, 2);
        assert_eq!(failover[1].payload[0], MSG_RUNTIME_CONFIG);
    }

    #[test]
    fn join_rejects_when_slots_exhausted_and_bounds_player_data_and_repeatable_order() {
        let mut p = Plugin::new();
        let mut log = Vec::new();

        // Fill all MAX_SLOTS with actor 1.
        let out1 = p.handle(
            1,
            PROTOCOL_EVENT,
            &encode_join("c1", "1.2.1.3", MAX_SLOTS as i32),
            1000,
            &mut log,
        );
        assert_eq!(out1[0].payload[0], MSG_JOINED);

        // Actor 2 exceeds MAX_SLOTS -> Joined(confirmed = false, []).
        let out2 = p.handle(
            2,
            PROTOCOL_EVENT,
            &encode_join("c2", "1.2.1.3", 1),
            1010,
            &mut log,
        );
        assert_eq!(out2.len(), 1);
        let mut r = BitReader::new(&out2[0].payload);
        assert_eq!(r.read_u8(), Some(MSG_JOINED));
        assert_eq!(r.read_bool(), Some(false));
        assert!(!p.peers.contains_key(&2));

        // Out-of-bounds SetPlayerData index is ignored.
        let bad_pd = encode_set_player_data(999, Some(&[1, 2]));
        assert!(
            p.handle(1, SIMULATION_EVENT, &bad_pd, 1020, &mut log)
                .is_empty()
        );
        assert!(p.player_data.is_empty());

        // Out-of-order repeatable input does not overwrite a newer tick's repeatable data.
        let newer_inp = encode_inputs(&[TickInput {
            tick: 5,
            player_index: 0,
            rpc: None,
            data: Some(vec![0x55]),
            flags: FLAG_REPEATABLE | FLAG_PLAYER_NOT_PRESENT,
        }]);
        let older_inp = encode_inputs(&[TickInput {
            tick: 3,
            player_index: 0,
            rpc: None,
            data: Some(vec![0x33]),
            flags: FLAG_REPEATABLE,
        }]);
        p.handle(1, INPUT_EVENT, &newer_inp, 1030, &mut log);
        p.handle(1, INPUT_EVENT, &older_inp, 1035, &mut log);
        let cached = p.last_repeatable.get(&0);
        assert_eq!(cached.map(|i| i.tick), Some(5));
        assert_eq!(cached.and_then(|i| i.data.as_deref()), Some(&[0x55][..]));
        assert_eq!(cached.map(|i| i.flags & FLAG_PLAYER_NOT_PRESENT), Some(0));
    }
}
