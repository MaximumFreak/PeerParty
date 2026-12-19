//! Photon Quantum deterministic simulation plugin (`DeterministicPlugin`, protocols 1.2.x and 3.x).
//!
//! Quantum is a deterministic rollback-lockstep engine: the server does not simulate
//! game state.
//! - Protocol 1.2.x: assigns player slots (`Join` -> `Joined`), collects `SessionConfig`
//!   and `RuntimeConfig` from the first client, broadcasts `SimulationStart`, multiplexes
//!   per-tick player inputs (`event 102`/`103`) into verified tick input sets, and sends
//!   periodic `ClockCorrect` packets.
//! - Protocol 3.x: accepts `StartRequest` (carrying `SessionConfig` + `RuntimeConfig`),
//!   broadcasts `SimulationStart` (with `InputDeltaCompression = false` so clients use
//!   uncompressed `event 102` framing), assigns player slots on `AddPlayer`/`RemovePlayer`,
//!   injects `AddPlayer` and `Command` payloads into verified tick RPC fields, relays
//!   `FrameSnapshot` for late joiners, and multiplexes verified ticks + clock sync on
//!   `event 102`.
//!
//! Event codes (client <-> actor 0):
//! - `100` (`PROTOCOL_EVENT`): reliable protocol messages (`Serializer`: `u8` id + body).
//! - `101` (`SIMULATION_EVENT`): simulation messages (same `Serializer` framing).
//! - `102` (`INPUT_EVENT`): packed `DeterministicTickInput` stream (and v3 verified ticks).
//! - `103` (`VERIFIED_INPUT_EVENT`): v1.2 verified inputs / v3 delta-compressed inputs.

use std::collections::{BTreeMap, HashMap, VecDeque};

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
const MSG_SET_PLAYER_DATA: u8 = 11; // v1.2 SetPlayerData; v3 AddPlayer
const MSG_DISCONNECT: u8 = 12;
const MSG_FRAME_SNAPSHOT: u8 = 13;
const MSG_COMMAND: u8 = 14;
const MSG_FRAME_SNAPSHOT_REQUEST: u8 = 17;
const MSG_REMOVE_PLAYER: u8 = 18;
const MSG_REMOVE_PLAYER_FAILED: u8 = 19;
const MSG_ADD_PLAYER_FAILED: u8 = 20;
const MSG_START_REQUEST: u8 = 21;
const MSG_GAME_RESULT: u8 = 22;

pub const FLAG_REPEATABLE: u8 = 0x01;
pub const FLAG_PLAYER_NOT_PRESENT: u8 = 0x02;
pub const FLAG_REPLACED_BY_SERVER: u8 = 0x04;
pub const FLAG_COMMAND: u8 = 0x08;

const MAX_STR_BYTES: usize = 4096;
const MAX_BLOB_BYTES: usize = 256 * 1024;
const MAX_SLOTS: usize = 64;
const MAX_INPUT_FIXED_SIZE: usize = 1023;
const MAX_MSGS_PER_PACKET: usize = 64;
const MAX_INPUTS_PER_PACKET: usize = 128;
const MAX_BUFFERED_TICKS: usize = 512;
const MAX_PENDING_RPCS_PER_SLOT: usize = 64;
const MAX_V3_TICK_HISTORY: usize = 256;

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

    fn read_raw_bytes(&mut self, len: usize) -> Option<Vec<u8>> {
        if len > MAX_BLOB_BYTES || self.remaining() < len.saturating_mul(8) {
            return None;
        }
        let mut buf = Vec::with_capacity(len);
        for _ in 0..len {
            buf.push(self.read_u8()?);
        }
        Some(buf)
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

    fn write_string(&mut self, s: Option<&str>) {
        match s {
            None => self.write_bool(true),
            Some(text) => {
                self.write_bool(false);
                let bytes = text.as_bytes();
                let len = bytes.len().min(MAX_STR_BYTES);
                self.write_u16(len as u16);
                for &b in &bytes[..len] {
                    self.write_u8(b);
                }
            }
        }
    }

    fn write_raw_bytes(&mut self, data: &[u8]) {
        for &b in data {
            self.write_u8(b);
        }
    }

    fn round_to_byte(&mut self) {
        let rem = self.bit_len % 8;
        if rem != 0 {
            self.write_bits(0, 8 - rem);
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
    /// Confirmed Quantum 1.2.x `Join` or 3.x `StartRequest` message (supported).
    SupportedJoin { version: String },
    /// Looks like a Quantum `Join`/`StartRequest` with an unsupported protocol version.
    UnsupportedVersion { version: String },
    /// Not a Quantum `Join`/`StartRequest` packet.
    NotQuantum,
}

/// Inspects an event 100 payload to see whether it is a Quantum `Join` (1.2.x) or
/// `StartRequest` (3.x) packet.
pub fn probe_event_100(bytes: &[u8]) -> Probe {
    let mut r = BitReader::new(bytes);
    let Some(msg_id) = r.read_u8() else {
        return Probe::NotQuantum;
    };
    if msg_id != MSG_JOIN && msg_id != MSG_START_REQUEST {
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
    // Quantum protocol versions are dotted numeric strings such as "1.2.2.0" or "3.0.1.0".
    let looks_semver =
        version.contains('.') && version.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    if !looks_semver {
        return Probe::NotQuantum;
    }
    if msg_id == MSG_JOIN && version.starts_with("1.2.") {
        // Verify trailing PlayerCount i32 is present.
        if r.read_i32().is_some() {
            return Probe::SupportedJoin { version };
        }
        return Probe::NotQuantum;
    }
    if msg_id == MSG_START_REQUEST && version.starts_with("3.") {
        // Verify trailing InitialTick i32 is present.
        if r.read_i32().is_some() {
            return Probe::SupportedJoin { version };
        }
        return Probe::NotQuantum;
    }
    Probe::UnsupportedVersion { version }
}

/// Parsed Quantum 3.x `DeterministicSessionConfig` (21 fields).
#[derive(Debug, Clone)]
struct SessionConfigV3 {
    player_count: i32,
    lockstep_simulation: bool,
    input_delta_compression: bool,
    input_delay_min: i32,
    input_delay_max: i32,
    input_delay_ping_start: i32,
    update_fps: i32,
    checksum_interval: i32,
    rollback_window: i32,
    input_hard_tolerance: i32,
    input_redundancy: i32,
    input_repeat_max_distance: i32,
    session_start_timeout: i32,
    time_correction_rate: i32,
    min_time_correction_frames: i32,
    min_offset_correction_diff: i32,
    time_scale_min: i32,
    time_scale_ping_min: i32,
    time_scale_ping_max: i32,
    checksum_cross_platform_determinism: bool,
    input_fixed_size: i32,
}

impl SessionConfigV3 {
    fn read(r: &mut BitReader<'_>) -> Option<Option<Self>> {
        if r.read_bool()? {
            return Some(None);
        }
        Some(Some(Self {
            player_count: r.read_i32()?,
            lockstep_simulation: r.read_bool()?,
            input_delta_compression: r.read_bool()?,
            input_delay_min: r.read_i32()?,
            input_delay_max: r.read_i32()?,
            input_delay_ping_start: r.read_i32()?,
            update_fps: r.read_i32()?,
            checksum_interval: r.read_i32()?,
            rollback_window: r.read_i32()?,
            input_hard_tolerance: r.read_i32()?,
            input_redundancy: r.read_i32()?,
            input_repeat_max_distance: r.read_i32()?,
            session_start_timeout: r.read_i32()?,
            time_correction_rate: r.read_i32()?,
            min_time_correction_frames: r.read_i32()?,
            min_offset_correction_diff: r.read_i32()?,
            time_scale_min: r.read_i32()?,
            time_scale_ping_min: r.read_i32()?,
            time_scale_ping_max: r.read_i32()?,
            checksum_cross_platform_determinism: r.read_bool()?,
            input_fixed_size: r.read_i32()?,
        }))
    }

    fn write(&self, w: &mut BitWriter) {
        w.write_bool(false); // is_null = false
        w.write_i32(self.player_count);
        w.write_bool(self.lockstep_simulation);
        w.write_bool(self.input_delta_compression);
        w.write_i32(self.input_delay_min);
        w.write_i32(self.input_delay_max);
        w.write_i32(self.input_delay_ping_start);
        w.write_i32(self.update_fps);
        w.write_i32(self.checksum_interval);
        w.write_i32(self.rollback_window);
        w.write_i32(self.input_hard_tolerance);
        w.write_i32(self.input_redundancy);
        w.write_i32(self.input_repeat_max_distance);
        w.write_i32(self.session_start_timeout);
        w.write_i32(self.time_correction_rate);
        w.write_i32(self.min_time_correction_frames);
        w.write_i32(self.min_offset_correction_diff);
        w.write_i32(self.time_scale_min);
        w.write_i32(self.time_scale_ping_min);
        w.write_i32(self.time_scale_ping_max);
        w.write_bool(self.checksum_cross_platform_determinism);
        w.write_i32(self.input_fixed_size);
    }

    fn to_timing(&self) -> SessionTiming {
        SessionTiming {
            player_count: self.player_count.clamp(1, MAX_SLOTS as i32),
            update_fps: self.update_fps.clamp(1, 240),
            input_hard_tolerance: self.input_hard_tolerance.clamp(1, 120),
            time_correction_rate: self.time_correction_rate.clamp(1, 60),
        }
    }
}

/// Decodes Quantum 3.x uncompressed client `event 102` inputs (`SimpleSerialize`).
pub fn decode_inputs_v3(bytes: &[u8], fixed_size: usize) -> Vec<TickInput> {
    let fixed_size = fixed_size.min(MAX_INPUT_FIXED_SIZE);
    let mut r = BitReader::new(bytes);
    let mut out = Vec::new();
    let min_bits = 8 + 32 + fixed_size.saturating_mul(8) + 1 + 8;
    while r.remaining() >= min_bits && out.len() < MAX_INPUTS_PER_PACKET {
        let Some(player_index) = r.read_u8().map(i32::from) else {
            break;
        };
        let Some(tick) = r.read_i32() else {
            break;
        };
        let Some(data_bytes) = r.read_raw_bytes(fixed_size) else {
            break;
        };
        let Some(has_rpc) = r.read_bool() else {
            break;
        };
        let rpc = if has_rpc {
            let Some(len) = r.read_u16().map(usize::from) else {
                break;
            };
            let Some(b) = r.read_raw_bytes(len) else {
                break;
            };
            Some(b)
        } else {
            None
        };
        let Some(flags) = r.read_u8() else {
            break;
        };
        out.push(TickInput {
            tick,
            player_index,
            rpc,
            data: if data_bytes.is_empty() {
                None
            } else {
                Some(data_bytes)
            },
            flags,
        });
    }
    out
}

/// Encodes a single Quantum 3.x verified tick on `event 102` for `DeterministicTickInputDecoder`.
fn encode_verified_tick_v3(
    max_ping: i32,
    server_time: f64,
    server_time_scale: f64,
    player_count: usize,
    input_fixed_size: usize,
    tick: i32,
    verified: &[TickInput],
) -> Vec<u8> {
    let player_count = player_count.clamp(1, MAX_SLOTS);
    let input_fixed_size = input_fixed_size.min(MAX_INPUT_FIXED_SIZE);
    let mut w = BitWriter::new();
    // DeterministicTickInputEncodeHeader
    w.write_i32(max_ping);
    w.write_f64(server_time);
    w.write_f64(server_time_scale);
    w.write_bits(player_count as u64, 8);
    w.write_bits(input_fixed_size as u64, 10);

    // Tick record
    w.round_to_byte();
    w.write_i32(tick);
    w.write_bool(true); // is_complete = true

    // InputSetMask: all `player_count` slots present
    let mask_a = if player_count >= 64 {
        u64::MAX
    } else {
        (1u64 << player_count) - 1
    };
    w.write_bits(mask_a, player_count.min(64));
    if player_count > 64 {
        let rem = player_count - 64;
        let mask_b = if rem >= 64 {
            u64::MAX
        } else {
            (1u64 << rem) - 1
        };
        w.write_bits(mask_b, rem);
    }

    let is_absent_shortcut = |inp: &TickInput| -> bool {
        inp.flags == (FLAG_REPEATABLE | FLAG_PLAYER_NOT_PRESENT)
            && inp.data.as_ref().is_none_or(Vec::is_empty)
            && inp.rpc.is_none()
    };

    // Pass 1: SerializeForDecoder
    for inp in verified.iter().take(player_count) {
        if is_absent_shortcut(inp) {
            w.write_bool(true);
            continue;
        }
        w.write_bool(false);
        if input_fixed_size > 0
            && let Some(data) = inp.data.as_deref()
            && !data.is_empty()
        {
            w.write_bool(true);
            if data.len() >= input_fixed_size {
                w.write_raw_bytes(&data[..input_fixed_size]);
            } else {
                w.write_raw_bytes(data);
                for _ in 0..(input_fixed_size - data.len()) {
                    w.write_u8(0);
                }
            }
        } else {
            w.write_bool(false);
        }
        w.write_bits(u64::from(inp.flags & 0x0F), 4);
    }

    // Pass 2: SerializeForDecoderRPC
    for inp in verified.iter().take(player_count) {
        if is_absent_shortcut(inp) {
            continue;
        }
        w.write_bytes(inp.rpc.as_deref());
    }

    w.finish()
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProtocolMode {
    Auto,
    V1_2,
    V3,
}

#[derive(Debug, Clone)]
struct PeerState {
    slots: Vec<i32>,
    started: bool,
    waiting_for_snapshot: bool,
    snapshot_source: Option<i32>,
    rtt: u32,
}

/// Per-room Photon Quantum deterministic simulation plugin (protocols 1.2.x and 3.x).
pub struct Plugin {
    mode: ProtocolMode,
    protocol_version: String,
    peers: BTreeMap<i32, PeerState>,
    next_slot: i32,
    config_requested_from: Option<i32>,
    session_config_raw: Option<(Vec<u8>, usize)>,
    v3_config: Option<SessionConfigV3>,
    v3_slots: Vec<Option<(i32, i32)>>,
    v3_pending_rpcs: HashMap<i32, VecDeque<(Vec<u8>, bool)>>,
    v3_start_tick: i32,
    v3_tick_history: VecDeque<(i32, Vec<u8>)>,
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
            mode: ProtocolMode::Auto,
            protocol_version: String::new(),
            peers: BTreeMap::new(),
            next_slot: 0,
            config_requested_from: None,
            session_config_raw: None,
            v3_config: None,
            v3_slots: Vec::new(),
            v3_pending_rpcs: HashMap::new(),
            v3_start_tick: 1,
            v3_tick_history: VecDeque::new(),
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

    fn v3_input_fixed_size(&self) -> usize {
        self.v3_config.as_ref().map_or(0, |c| {
            c.input_fixed_size.clamp(0, MAX_INPUT_FIXED_SIZE as i32) as usize
        })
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
                self.v3_pending_rpcs.remove(slot);
                for map in self.pending_inputs.values_mut() {
                    map.remove(slot);
                }
            }
            for owner in &mut self.v3_slots {
                if owner.is_some_and(|(a, _)| a == actor) {
                    *owner = None;
                }
            }
            log.push(format!(
                "photon quantum: actor {actor} left (slots {:?}, {} peers remaining)",
                peer.slots,
                self.peers.len()
            ));
        }
        let mut out = Vec::new();
        if self.mode == ProtocolMode::V3 {
            let replacement = self
                .peers
                .iter()
                .find(|&(_, p)| p.started && !p.waiting_for_snapshot)
                .map(|(&a, _)| a);
            match replacement {
                None => {
                    for peer in self.peers.values_mut() {
                        peer.waiting_for_snapshot = false;
                        peer.snapshot_source = None;
                    }
                }
                Some(src) => {
                    let mut need_reissue = false;
                    for peer in self.peers.values_mut() {
                        if peer.waiting_for_snapshot && peer.snapshot_source == Some(actor) {
                            peer.snapshot_source = Some(src);
                            need_reissue = true;
                        }
                    }
                    if need_reissue {
                        out.push(OutEvent {
                            to: src,
                            code: PROTOCOL_EVENT,
                            reliable: true,
                            payload: encode_frame_snapshot_request(0),
                        });
                    }
                }
            }
            return out;
        }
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
        let base_tick = if self.mode == ProtocolMode::V3 {
            self.v3_start_tick
        } else {
            0
        };
        let target_tick = base_tick.saturating_add(((elapsed_ms * fps) / 1000) as i32);

        // Flush ticks that have all active players' inputs OR have hit the hard tolerance deadline.
        // In v3, when no players have been added yet, advance ticks on the simulation clock so
        // clients receive verified ticks and AddPlayer confirmations promptly.
        let mut flushed = 0usize;
        while flushed < 16 {
            let tick = self.next_verified_tick;
            let ready = if self.mode == ProtocolMode::V3 && !self.has_active_slots() {
                target_tick >= tick || self.has_pending_v3_rpcs()
            } else {
                self.all_active_inputs_ready(tick)
                    || target_tick >= tick + self.timing.input_hard_tolerance.max(1)
            };
            if !ready {
                break;
            }
            self.emit_verified_tick(tick, now, &mut out);
            self.next_verified_tick = tick.saturating_add(1);
            flushed += 1;
        }

        // Periodic ClockCorrect (v1.2 only; v3 embeds ServerTime/ServerTimeScale in event 102).
        if self.mode != ProtocolMode::V3 {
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
                    if self.mode == ProtocolMode::V3 {
                        break;
                    }
                    if self.mode == ProtocolMode::Auto {
                        self.mode = ProtocolMode::V1_2;
                    }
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
                                waiting_for_snapshot: false,
                                snapshot_source: None,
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
                MSG_START_REQUEST => {
                    if self.mode == ProtocolMode::V1_2 {
                        break;
                    }
                    self.mode = ProtocolMode::V3;
                    let Some(id) = r.read_string() else { break };
                    let Some(ver) = r.read_string() else { break };
                    let Some(initial_tick) = r.read_i32() else {
                        break;
                    };
                    let Some(session_cfg) = SessionConfigV3::read(&mut r) else {
                        break;
                    };
                    let Some(runtime_cfg) = r.read_bytes() else {
                        break;
                    };
                    let ver_str = ver.unwrap_or_default();
                    if self.protocol_version.is_empty() {
                        self.protocol_version = ver_str.clone();
                    }
                    self.peers.entry(sender).or_insert_with(|| PeerState {
                        slots: Vec::new(),
                        started: false,
                        waiting_for_snapshot: false,
                        snapshot_source: None,
                        rtt: 0,
                    });
                    if self.sim_start_ms.is_none() {
                        let Some(mut cfg) = session_cfg else {
                            log.push(format!(
                                "photon quantum v3: actor {sender} StartRequest missing SessionConfig"
                            ));
                            continue;
                        };
                        // Force uncompressed event 102 framing so server/client use SimpleSerialize
                        // and DeterministicTickInputDecoder without delta-compression state.
                        cfg.input_delta_compression = false;
                        self.timing = cfg.to_timing();
                        self.v3_slots = vec![None; self.timing.player_count as usize];
                        self.v3_start_tick = if initial_tick > 0 {
                            initial_tick.saturating_add(1)
                        } else {
                            cfg.rollback_window.clamp(1, 600)
                        };
                        self.next_verified_tick = self.v3_start_tick;
                        self.sim_start_ms = Some(now);
                        self.last_clock_ms = now;
                        log.push(format!(
                            "photon quantum v3: starting simulation from actor {sender} (id={}, ver={}, players={}, fps={}, rollback={}, fixed_size={}, start_tick={})",
                            id.as_deref().unwrap_or(""),
                            ver_str,
                            self.timing.player_count,
                            self.timing.update_fps,
                            cfg.rollback_window,
                            cfg.input_fixed_size,
                            self.v3_start_tick,
                        ));
                        self.v3_config = Some(cfg);
                        self.runtime_config = Some(runtime_cfg.unwrap_or_default());
                        self.send_sim_start_v3(sender, 0.0, false, &mut out);
                    } else if let Some(start_ms) = self.sim_start_ms {
                        let elapsed = now.saturating_sub(start_ms).max(0) as f64 / 1000.0;
                        let snapshot_source = self
                            .peers
                            .iter()
                            .find(|&(&a, p)| a != sender && p.started && !p.waiting_for_snapshot)
                            .map(|(&a, _)| a);
                        let need_snapshot = self.next_verified_tick > self.v3_start_tick
                            && snapshot_source.is_some();
                        log.push(format!(
                            "photon quantum v3: actor {sender} joined running session (id={}, ver={}, tick={}, need_snapshot={need_snapshot})",
                            id.as_deref().unwrap_or(""),
                            ver_str,
                            self.next_verified_tick
                        ));
                        self.send_sim_start_v3(sender, elapsed, need_snapshot, &mut out);
                        if need_snapshot && let Some(src) = snapshot_source {
                            if let Some(peer) = self.peers.get_mut(&sender) {
                                peer.snapshot_source = Some(src);
                            }
                            out.push(OutEvent {
                                to: src,
                                code: PROTOCOL_EVENT,
                                reliable: true,
                                payload: encode_frame_snapshot_request(0),
                            });
                        }
                    }
                }
                MSG_SESSION_CONFIG => {
                    if self.mode == ProtocolMode::V3 {
                        break;
                    }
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
                    if self.mode == ProtocolMode::V3 {
                        break;
                    }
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
                    if self.mode == ProtocolMode::V3 {
                        // Quantum 3.x AddPlayer { PlayerSlot, Data }
                        let player_slot = index;
                        let raw_data = data.unwrap_or_default();
                        if raw_data.len() > u16::MAX as usize - 8 {
                            log.push(format!(
                                "photon quantum v3: rejecting AddPlayer from actor {sender} slot={player_slot} (data too large: {} bytes)",
                                raw_data.len()
                            ));
                            out.push(OutEvent {
                                to: sender,
                                code: PROTOCOL_EVENT,
                                reliable: true,
                                payload: encode_add_player_failed(
                                    player_slot,
                                    "Player data too large",
                                ),
                            });
                            continue;
                        }
                        let existing_idx = self
                            .v3_slots
                            .iter()
                            .position(|s| *s == Some((sender, player_slot)));
                        let assigned_idx =
                            existing_idx.or_else(|| self.v3_slots.iter().position(Option::is_none));
                        let Some(player_idx) = assigned_idx else {
                            log.push(format!(
                                "photon quantum v3: rejecting AddPlayer from actor {sender} slot={player_slot} (room full)"
                            ));
                            out.push(OutEvent {
                                to: sender,
                                code: PROTOCOL_EVENT,
                                reliable: true,
                                payload: encode_add_player_failed(player_slot, "Room is full"),
                            });
                            continue;
                        };
                        self.v3_slots[player_idx] = Some((sender, player_slot));
                        if let Some(peer) = self.peers.get_mut(&sender)
                            && !peer.slots.contains(&(player_idx as i32))
                        {
                            peer.slots.push(player_idx as i32);
                        }
                        let mut rpc = Vec::with_capacity(8 + raw_data.len());
                        rpc.extend_from_slice(&sender.to_le_bytes());
                        rpc.extend_from_slice(&player_slot.to_le_bytes());
                        rpc.extend_from_slice(&raw_data);
                        let queue = self.v3_pending_rpcs.entry(player_idx as i32).or_default();
                        if queue.len() < MAX_PENDING_RPCS_PER_SLOT {
                            queue.push_back((rpc, false));
                        }
                        log.push(format!(
                            "photon quantum v3: AddPlayer from actor {sender} slot={player_slot} -> player_idx={player_idx} ({} bytes)",
                            raw_data.len()
                        ));
                    } else {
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
                }
                MSG_REMOVE_PLAYER => {
                    let Some(player_slot) = r.read_i32() else {
                        break;
                    };
                    if let Some(player_idx) = self
                        .v3_slots
                        .iter()
                        .position(|s| *s == Some((sender, player_slot)))
                    {
                        self.v3_slots[player_idx] = None;
                        let idx_i32 = player_idx as i32;
                        if let Some(peer) = self.peers.get_mut(&sender) {
                            peer.slots.retain(|&s| s != idx_i32);
                        }
                        self.last_repeatable.remove(&idx_i32);
                        self.v3_pending_rpcs.remove(&idx_i32);
                        for map in self.pending_inputs.values_mut() {
                            map.remove(&idx_i32);
                        }
                        log.push(format!(
                            "photon quantum v3: RemovePlayer from actor {sender} slot={player_slot} (player_idx={player_idx})"
                        ));
                    } else {
                        out.push(OutEvent {
                            to: sender,
                            code: PROTOCOL_EVENT,
                            reliable: true,
                            payload: encode_remove_player_failed(
                                player_slot,
                                "Player slot not found",
                            ),
                        });
                    }
                }
                MSG_COMMAND => {
                    let Some(player_slot) = r.read_i32() else {
                        break;
                    };
                    let Some(_predicted_tick) = r.read_i32() else {
                        break;
                    };
                    let Some(data) = r.read_bytes() else { break };
                    if let Some(player_idx) = self
                        .v3_slots
                        .iter()
                        .position(|s| *s == Some((sender, player_slot)))
                        && let Some(bytes) = data
                    {
                        let queue = self.v3_pending_rpcs.entry(player_idx as i32).or_default();
                        if queue.len() < MAX_PENDING_RPCS_PER_SLOT {
                            queue.push_back((bytes, true));
                        }
                    }
                }
                MSG_FRAME_SNAPSHOT_REQUEST => {
                    let Some(_ref_tick) = r.read_i32() else {
                        break;
                    };
                }
                MSG_GAME_RESULT => {
                    break;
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
                    if self.mode == ProtocolMode::V3 {
                        let waiting: Vec<i32> = self
                            .peers
                            .iter()
                            .filter(|&(&a, p)| a != sender && p.waiting_for_snapshot)
                            .map(|(&a, _)| a)
                            .collect();
                        let targets: Vec<i32> = if waiting.is_empty() {
                            self.peers
                                .keys()
                                .copied()
                                .filter(|&a| a != sender)
                                .collect()
                        } else {
                            waiting
                        };
                        for actor in targets {
                            out.push(OutEvent {
                                to: actor,
                                code: PROTOCOL_EVENT,
                                reliable: true,
                                payload: payload.clone(),
                            });
                            if last && let Some(p) = self.peers.get_mut(&actor) {
                                p.waiting_for_snapshot = false;
                                p.snapshot_source = None;
                                // Replay any verified ticks already emitted after the snapshot
                                // tick so the late joiner's decoder has a contiguous stream.
                                for (hist_tick, hist_payload) in &self.v3_tick_history {
                                    if *hist_tick > tick {
                                        out.push(OutEvent {
                                            to: actor,
                                            code: INPUT_EVENT,
                                            reliable: true,
                                            payload: hist_payload.clone(),
                                        });
                                    }
                                }
                            }
                        }
                    } else {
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
        let inputs = if self.mode == ProtocolMode::V3 {
            decode_inputs_v3(bytes, self.v3_input_fixed_size())
        } else {
            decode_inputs(bytes)
        };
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
                self.emit_verified_tick(tick, now, &mut out);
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

    fn send_sim_start_v3(
        &mut self,
        actor: i32,
        server_time: f64,
        waiting_for_snapshot: bool,
        out: &mut Out,
    ) {
        let payload = encode_simulation_start_v3(
            false,
            server_time,
            waiting_for_snapshot,
            self.runtime_config.as_deref(),
            self.v3_config.as_ref(),
        );
        if let Some(peer) = self.peers.get_mut(&actor) {
            peer.started = true;
            peer.waiting_for_snapshot = waiting_for_snapshot;
        }
        out.push(OutEvent {
            to: actor,
            code: PROTOCOL_EVENT,
            reliable: true,
            payload,
        });
    }

    fn has_active_slots(&self) -> bool {
        self.peers
            .values()
            .any(|p| p.started && !p.waiting_for_snapshot && !p.slots.is_empty())
    }

    fn has_pending_v3_rpcs(&self) -> bool {
        self.v3_pending_rpcs.values().any(|q| !q.is_empty())
    }

    fn all_active_inputs_ready(&self, tick: i32) -> bool {
        let active_slots: Vec<i32> = self
            .peers
            .values()
            .filter(|p| p.started && !p.waiting_for_snapshot)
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

    fn emit_verified_tick(&mut self, tick: i32, now: i64, out: &mut Out) {
        let received = self.pending_inputs.remove(&tick).unwrap_or_default();
        if self.mode == ProtocolMode::V3 {
            let total_slots = self.timing.player_count.clamp(1, MAX_SLOTS as i32);
            let mut verified = Vec::with_capacity(total_slots as usize);
            for slot in 0..total_slots {
                let pending_rpc = self
                    .v3_pending_rpcs
                    .get_mut(&slot)
                    .and_then(VecDeque::pop_front);
                let occupied = self
                    .v3_slots
                    .get(slot as usize)
                    .is_some_and(Option::is_some);
                let mut entry = if let Some(inp) = received.get(&slot) {
                    inp.clone()
                } else if occupied {
                    if let Some(prev) = self.last_repeatable.get(&slot) {
                        TickInput {
                            tick,
                            player_index: slot,
                            rpc: None,
                            data: prev.data.clone(),
                            flags: FLAG_REPLACED_BY_SERVER | FLAG_REPEATABLE,
                        }
                    } else {
                        TickInput {
                            tick,
                            player_index: slot,
                            rpc: None,
                            data: None,
                            flags: FLAG_REPLACED_BY_SERVER,
                        }
                    }
                } else {
                    TickInput {
                        tick,
                        player_index: slot,
                        rpc: None,
                        data: None,
                        flags: FLAG_REPEATABLE | FLAG_PLAYER_NOT_PRESENT,
                    }
                };
                if let Some((rpc_bytes, is_cmd)) = pending_rpc {
                    entry.rpc = Some(rpc_bytes);
                    if is_cmd {
                        entry.flags |= FLAG_COMMAND;
                    } else {
                        entry.flags &= !(FLAG_COMMAND | FLAG_PLAYER_NOT_PRESENT);
                    }
                }
                verified.push(entry);
            }
            let max_ping = self
                .peers
                .values()
                .filter(|p| p.started)
                .map(|p| p.rtt.min(i32::MAX as u32) as i32)
                .max()
                .unwrap_or(0);
            let server_secs = self
                .sim_start_ms
                .map_or(0.0, |s| now.saturating_sub(s).max(0) as f64 / 1000.0);
            let payload = encode_verified_tick_v3(
                max_ping,
                server_secs,
                1.0,
                total_slots as usize,
                self.v3_input_fixed_size(),
                tick,
                &verified,
            );
            if self.v3_tick_history.len() >= MAX_V3_TICK_HISTORY {
                self.v3_tick_history.pop_front();
            }
            self.v3_tick_history.push_back((tick, payload.clone()));
            for (&actor, peer) in &self.peers {
                if peer.started && !peer.waiting_for_snapshot {
                    out.push(OutEvent {
                        to: actor,
                        code: INPUT_EVENT,
                        reliable: true,
                        payload: payload.clone(),
                    });
                }
            }
            return;
        }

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

fn encode_simulation_start_v3(
    reconnect: bool,
    server_time: f64,
    waiting_for_snapshot: bool,
    runtime_config: Option<&[u8]>,
    session_config: Option<&SessionConfigV3>,
) -> Vec<u8> {
    let mut w = BitWriter::new();
    w.write_u8(MSG_SIMULATION_START);
    w.write_bool(reconnect);
    w.write_f64(server_time);
    w.write_bool(waiting_for_snapshot);
    w.write_bytes(runtime_config);
    match session_config {
        Some(cfg) => cfg.write(&mut w),
        None => w.write_bool(true),
    }
    w.finish()
}

fn encode_frame_snapshot_request(reference_tick: i32) -> Vec<u8> {
    let mut w = BitWriter::new();
    w.write_u8(MSG_FRAME_SNAPSHOT_REQUEST);
    w.write_i32(reference_tick);
    w.finish()
}

fn encode_add_player_failed(player_slot: i32, message: &str) -> Vec<u8> {
    let mut w = BitWriter::new();
    w.write_u8(MSG_ADD_PLAYER_FAILED);
    w.write_i32(player_slot);
    w.write_string(Some(message));
    w.finish()
}

fn encode_remove_player_failed(player_slot: i32, message: &str) -> Vec<u8> {
    let mut w = BitWriter::new();
    w.write_u8(MSG_REMOVE_PLAYER_FAILED);
    w.write_i32(player_slot);
    w.write_string(Some(message));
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

    fn sample_v3_config(player_count: i32, input_fixed_size: i32) -> SessionConfigV3 {
        SessionConfigV3 {
            player_count,
            lockstep_simulation: false,
            input_delta_compression: true, // server must force this false in SimulationStart
            input_delay_min: 2,
            input_delay_max: 60,
            input_delay_ping_start: 100,
            update_fps: 60,
            checksum_interval: 60,
            rollback_window: 60,
            input_hard_tolerance: 8,
            input_redundancy: 3,
            input_repeat_max_distance: 10,
            session_start_timeout: 1,
            time_correction_rate: 4,
            min_time_correction_frames: 1,
            min_offset_correction_diff: 1,
            time_scale_min: 100,
            time_scale_ping_min: 100,
            time_scale_ping_max: 300,
            checksum_cross_platform_determinism: false,
            input_fixed_size,
        }
    }

    fn encode_start_request(
        id: &str,
        version: &str,
        initial_tick: i32,
        cfg: &SessionConfigV3,
        runtime_cfg: &[u8],
    ) -> Vec<u8> {
        let mut w = BitWriter::new();
        w.write_u8(MSG_START_REQUEST);
        w.write_string(Some(id));
        w.write_string(Some(version));
        w.write_i32(initial_tick);
        cfg.write(&mut w);
        w.write_bytes(Some(runtime_cfg));
        w.finish()
    }

    fn encode_v3_client_input(player_index: u8, tick: i32, data: &[u8], flags: u8) -> Vec<u8> {
        let mut w = BitWriter::new();
        w.write_u8(player_index);
        w.write_i32(tick);
        w.write_raw_bytes(data);
        w.write_bool(false); // ignoreRpc = true
        w.write_u8(flags);
        w.finish()
    }

    fn decode_v3_verified_packet(bytes: &[u8]) -> (i32, usize, usize, i32, Vec<TickInput>) {
        let mut r = BitReader::new(bytes);
        let max_ping = r.read_i32().expect("max_ping");
        let _server_time = r.read_f64().expect("server_time");
        let _server_time_scale = r.read_f64().expect("server_time_scale");
        let player_count = r.read_bits(8).expect("player_count") as usize;
        let fixed_size = r.read_bits(10).expect("fixed_size") as usize;
        // RoundToByte
        let rem = r.bit_pos % 8;
        if rem != 0 {
            let _ = r.read_bits(8 - rem);
        }
        let tick = r.read_i32().expect("tick");
        let is_complete = r.read_bool().expect("is_complete");
        assert!(is_complete);
        let mask = r.read_bits(player_count).expect("mask");
        let mut slots = Vec::new();
        let mut items = Vec::new();
        for p in 0..player_count {
            if (mask >> p) & 1 != 0 {
                slots.push(p as i32);
                let absent = r.read_bool().expect("absent");
                if absent {
                    items.push(TickInput {
                        tick,
                        player_index: p as i32,
                        rpc: None,
                        data: None,
                        flags: FLAG_REPEATABLE | FLAG_PLAYER_NOT_PRESENT,
                    });
                } else {
                    let has_data = r.read_bool().expect("has_data");
                    let data = if has_data {
                        Some(r.read_raw_bytes(fixed_size).expect("fixed data"))
                    } else {
                        None
                    };
                    let flags = r.read_bits(4).expect("flags") as u8;
                    items.push(TickInput {
                        tick,
                        player_index: p as i32,
                        rpc: None,
                        data,
                        flags,
                    });
                }
            }
        }
        for item in &mut items {
            if item.flags == (FLAG_REPEATABLE | FLAG_PLAYER_NOT_PRESENT)
                && item.data.is_none()
                && item.rpc.is_none()
            {
                continue;
            }
            item.rpc = r.read_bytes().expect("rpc");
        }
        (max_ping, player_count, fixed_size, tick, items)
    }

    #[test]
    fn v3_probe_start_request_add_player_command_inputs_and_late_snapshot() {
        let cfg = sample_v3_config(2, 4);
        let req1 = encode_start_request("client-1", "3.0.1.0", 0, &cfg, &[0xde, 0xad]);
        assert_eq!(
            probe_event_100(&req1),
            Probe::SupportedJoin {
                version: "3.0.1.0".to_string()
            }
        );

        let mut p = Plugin::new();
        let mut log = Vec::new();

        // Actor 1 sends StartRequest -> gets SimulationStart with InputDeltaCompression=false.
        let out1 = p.handle(1, PROTOCOL_EVENT, &req1, 1000, &mut log);
        assert_eq!(out1.len(), 1);
        assert_eq!(out1[0].to, 1);
        let mut sr = BitReader::new(&out1[0].payload);
        assert_eq!(sr.read_u8(), Some(MSG_SIMULATION_START));
        assert_eq!(sr.read_bool(), Some(false)); // Reconnect
        assert_eq!(sr.read_f64(), Some(0.0)); // ServerTime
        assert_eq!(sr.read_bool(), Some(false)); // WaitingForSnapshot
        assert_eq!(sr.read_bytes(), Some(Some(vec![0xde, 0xad])));
        let echoed_cfg = SessionConfigV3::read(&mut sr).expect("cfg").expect("some");
        assert!(!echoed_cfg.input_delta_compression);
        assert_eq!(echoed_cfg.input_fixed_size, 4);

        // Actor 1 sends AddPlayer(slot=0, data=[7, 8]).
        let mut add1 = BitWriter::new();
        add1.write_u8(MSG_SET_PLAYER_DATA);
        add1.write_i32(0);
        add1.write_bytes(Some(&[7, 8]));
        assert!(
            p.handle(1, PROTOCOL_EVENT, &add1.finish(), 1010, &mut log)
                .is_empty()
        );

        // Actor 1 sends input for tick 60 (RollbackWindow) -> verified tick 60 emitted with AddPlayer RPC.
        let inp1 = encode_v3_client_input(0, 60, &[1, 2, 3, 4], FLAG_REPEATABLE);
        let out_t60 = p.handle(1, INPUT_EVENT, &inp1, 1020, &mut log);
        assert_eq!(out_t60.len(), 1);
        assert_eq!(out_t60[0].code, INPUT_EVENT);
        let (_ping, pc, fs, tick, items) = decode_v3_verified_packet(&out_t60[0].payload);
        assert_eq!((pc, fs, tick), (2, 4, 60));
        assert_eq!(items[0].data.as_deref(), Some(&[1, 2, 3, 4][..]));
        assert_eq!(items[0].flags & FLAG_COMMAND, 0);
        // AddPlayer RPC = [actor=1 LE][slot=0 LE][7, 8]
        assert_eq!(
            items[0].rpc.as_deref(),
            Some(&[1, 0, 0, 0, 0, 0, 0, 0, 7, 8][..])
        );
        assert_eq!(items[1].flags, FLAG_REPEATABLE | FLAG_PLAYER_NOT_PRESENT);

        // Actor 1 sends Command(slot=0, predicted=61, data=[9, 9]) + tick 61 input.
        let mut cmd = BitWriter::new();
        cmd.write_u8(MSG_COMMAND);
        cmd.write_i32(0);
        cmd.write_i32(61);
        cmd.write_bytes(Some(&[9, 9]));
        p.handle(1, PROTOCOL_EVENT, &cmd.finish(), 1030, &mut log);
        let inp1_61 = encode_v3_client_input(0, 61, &[5, 6, 7, 8], 0);
        let out_t61 = p.handle(1, INPUT_EVENT, &inp1_61, 1035, &mut log);
        let (_, _, _, tick61, items61) = decode_v3_verified_packet(&out_t61[0].payload);
        assert_eq!(tick61, 61);
        assert_ne!(items61[0].flags & FLAG_COMMAND, 0);
        assert_eq!(items61[0].rpc.as_deref(), Some(&[9, 9][..]));

        // Actor 2 joins late -> gets SimulationStart(WaitingForSnapshot=true) and actor 1 gets FrameSnapshotRequest.
        let req2 = encode_start_request("client-2", "3.0.1.0", 0, &cfg, &[0xde, 0xad]);
        let out2 = p.handle(2, PROTOCOL_EVENT, &req2, 1050, &mut log);
        assert_eq!(out2.len(), 2);
        assert_eq!(out2[0].to, 2);
        assert_eq!(out2[1].to, 1);
        assert_eq!(out2[1].payload[0], MSG_FRAME_SNAPSHOT_REQUEST);

        // Actor 1 replies with FrameSnapshot(tick=60, last=true) -> relayed to actor 2,
        // clearing waiting_for_snapshot and replaying verified tick 61 from history.
        let snap = encode_frame_snapshot(60, 3, true, Some(&[0xaa, 0xbb, 0xcc]));
        let snap_out = p.handle(1, PROTOCOL_EVENT, &snap, 1060, &mut log);
        assert_eq!(snap_out.len(), 2);
        assert_eq!(snap_out[0].to, 2);
        assert_eq!(snap_out[0].payload[0], MSG_FRAME_SNAPSHOT);
        assert_eq!(snap_out[1].to, 2);
        assert_eq!(snap_out[1].code, INPUT_EVENT);
        let (_, _, _, replayed_tick, _) = decode_v3_verified_packet(&snap_out[1].payload);
        assert_eq!(replayed_tick, 61);
        assert!(!p.peers[&2].waiting_for_snapshot);
    }

    #[test]
    fn v3_review_edge_cases_snapshot_failover_guards_and_slot_cleanup() {
        let mut p = Plugin::new();
        let mut log = Vec::new();
        let cfg = sample_v3_config(4, 4);

        // Start session with actors 1 and 2 running past start tick.
        let req1 = encode_start_request("c1", "3.0.1.0", 0, &cfg, &[1]);
        let _ = p.handle(1, PROTOCOL_EVENT, &req1, 1000, &mut log);
        let req2 = encode_start_request("c2", "3.0.1.0", 0, &cfg, &[1]);
        let _ = p.handle(2, PROTOCOL_EVENT, &req2, 1005, &mut log);

        // Stray v1.2 MSG_JOIN must be ignored in V3 mode.
        let mut v12_join = BitWriter::new();
        v12_join.write_u8(MSG_JOIN);
        v12_join.write_string(Some("legacy"));
        v12_join.write_string(Some("1.2.4"));
        v12_join.write_i32(1);
        let join_out = p.handle(9, PROTOCOL_EVENT, &v12_join.finish(), 1006, &mut log);
        assert!(join_out.is_empty());
        assert!(!p.peers.contains_key(&9));

        // Oversized AddPlayer data must be rejected without assigning a slot.
        let mut big_add = BitWriter::new();
        big_add.write_u8(MSG_SET_PLAYER_DATA);
        big_add.write_i32(0);
        let big_buf = vec![0xabu8; u16::MAX as usize - 4];
        big_add.write_bytes(Some(&big_buf));
        let big_out = p.handle(1, PROTOCOL_EVENT, &big_add.finish(), 1007, &mut log);
        assert_eq!(big_out.len(), 1);
        assert_eq!(big_out[0].payload[0], MSG_ADD_PLAYER_FAILED);
        assert!(p.v3_slots.iter().all(Option::is_none));

        // Advance one tick so actor 3 needs a snapshot on late join.
        let mut add1 = BitWriter::new();
        add1.write_u8(MSG_SET_PLAYER_DATA);
        add1.write_i32(0);
        add1.write_bytes(Some(&[1]));
        let _ = p.handle(1, PROTOCOL_EVENT, &add1.finish(), 1010, &mut log);
        let inp60 = encode_v3_client_input(0, 60, &[1, 2, 3, 4], 0);
        let _ = p.handle(1, INPUT_EVENT, &inp60, 1015, &mut log);
        // Buffer a future tick input on slot 0, then remove actor 1's slot -> pending_inputs pruned.
        let inp65 = encode_v3_client_input(0, 65, &[9, 9, 9, 9], 0);
        let _ = p.handle(1, INPUT_EVENT, &inp65, 1016, &mut log);
        assert!(
            p.pending_inputs
                .get(&65)
                .is_some_and(|m| m.contains_key(&0))
        );
        let mut rem1 = BitWriter::new();
        rem1.write_u8(MSG_REMOVE_PLAYER);
        rem1.write_i32(0);
        let _ = p.handle(1, PROTOCOL_EVENT, &rem1.finish(), 1017, &mut log);
        assert!(
            p.pending_inputs
                .get(&65)
                .is_none_or(|m| !m.contains_key(&0))
        );

        // Actor 3 late-joins -> snapshot requested from actor 1.
        let req3 = encode_start_request("c3", "3.0.1.0", 0, &cfg, &[1]);
        let out3 = p.handle(3, PROTOCOL_EVENT, &req3, 1020, &mut log);
        assert_eq!(out3.len(), 2);
        assert_eq!(out3[1].to, 1);
        assert_eq!(out3[1].payload[0], MSG_FRAME_SNAPSHOT_REQUEST);
        assert_eq!(p.peers[&3].snapshot_source, Some(1));

        // Actor 1 disconnects before replying -> snapshot request re-issued to actor 2.
        let left_out = p.left(1, &mut log);
        assert_eq!(left_out.len(), 1);
        assert_eq!(left_out[0].to, 2);
        assert_eq!(left_out[0].payload[0], MSG_FRAME_SNAPSHOT_REQUEST);
        assert!(p.peers[&3].waiting_for_snapshot);
        assert_eq!(p.peers[&3].snapshot_source, Some(2));
    }
}
