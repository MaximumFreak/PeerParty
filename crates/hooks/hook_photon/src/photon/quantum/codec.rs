use super::*;

/// LSB-first bit reader matching `Photon.Deterministic.BitStream`.
pub(super) struct BitReader<'a> {
    data: &'a [u8],
    pub(super) bit_pos: usize,
    bit_len: usize,
}

impl<'a> BitReader<'a> {
    pub(super) fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            bit_pos: 0,
            bit_len: data.len().saturating_mul(8),
        }
    }

    pub(super) fn remaining(&self) -> usize {
        self.bit_len.saturating_sub(self.bit_pos)
    }

    pub(super) fn read_bits(&mut self, count: usize) -> Option<u64> {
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

    pub(super) fn read_bool(&mut self) -> Option<bool> {
        self.read_bits(1).map(|v| v != 0)
    }

    pub(super) fn read_u8(&mut self) -> Option<u8> {
        self.read_bits(8).map(|v| v as u8)
    }

    pub(super) fn read_u16(&mut self) -> Option<u16> {
        self.read_bits(16).map(|v| v as u16)
    }

    pub(super) fn read_u32(&mut self) -> Option<u32> {
        self.read_bits(32).map(|v| v as u32)
    }

    pub(super) fn read_i32(&mut self) -> Option<i32> {
        self.read_u32().map(|v| v as i32)
    }

    pub(super) fn read_u64(&mut self) -> Option<u64> {
        let lo = self.read_u32()? as u64;
        let hi = self.read_u32()? as u64;
        Some(lo | (hi << 32))
    }

    pub(super) fn read_f64(&mut self) -> Option<f64> {
        let mut bytes = [0u8; 8];
        for b in &mut bytes {
            *b = self.read_u8()?;
        }
        Some(f64::from_le_bytes(bytes))
    }

    /// `BitStream.Serialize(ref string)`: 1-bit `is_null` (`1` = null), `u16` byte len, UTF-8 bytes.
    pub(super) fn read_string(&mut self) -> Option<Option<String>> {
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
    pub(super) fn read_bytes(&mut self) -> Option<Option<Vec<u8>>> {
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

    pub(super) fn read_raw_bytes(&mut self, len: usize) -> Option<Vec<u8>> {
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
    pub(super) fn peek_bits_slice(
        &self,
        start_bit: usize,
        bit_count: usize,
    ) -> Option<(Vec<u8>, usize)> {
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
pub(super) struct BitWriter {
    buf: Vec<u8>,
    bit_len: usize,
}

impl BitWriter {
    pub(super) fn new() -> Self {
        Self {
            buf: Vec::new(),
            bit_len: 0,
        }
    }

    pub(super) fn write_bits(&mut self, val: u64, count: usize) {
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

    pub(super) fn write_bool(&mut self, v: bool) {
        self.write_bits(u64::from(v), 1);
    }

    pub(super) fn write_u8(&mut self, v: u8) {
        self.write_bits(u64::from(v), 8);
    }

    pub(super) fn write_u16(&mut self, v: u16) {
        self.write_bits(u64::from(v), 16);
    }

    pub(super) fn write_u32(&mut self, v: u32) {
        self.write_bits(u64::from(v), 32);
    }

    pub(super) fn write_i32(&mut self, v: i32) {
        self.write_u32(v as u32);
    }

    pub(super) fn write_f64(&mut self, v: f64) {
        for b in v.to_le_bytes() {
            self.write_u8(b);
        }
    }

    pub(super) fn write_bytes(&mut self, data: Option<&[u8]>) {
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

    pub(super) fn write_i32s(&mut self, vals: Option<&[i32]>) {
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

    pub(super) fn write_string(&mut self, s: Option<&str>) {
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

    pub(super) fn write_raw_bytes(&mut self, data: &[u8]) {
        for &b in data {
            self.write_u8(b);
        }
    }

    pub(super) fn round_to_byte(&mut self) {
        let rem = self.bit_len % 8;
        if rem != 0 {
            self.write_bits(0, 8 - rem);
        }
    }

    pub(super) fn write_raw_bits(&mut self, bits: &[u8], bit_len: usize) {
        let clamped = bit_len.min(bits.len().saturating_mul(8));
        for idx in 0..clamped {
            let b = (bits[idx / 8] >> (idx % 8)) & 1;
            self.write_bool(b != 0);
        }
    }

    pub(super) fn finish(self) -> Vec<u8> {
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
pub(super) struct SessionConfigV3 {
    pub(super) player_count: i32,
    pub(super) lockstep_simulation: bool,
    pub(super) input_delta_compression: bool,
    pub(super) input_delay_min: i32,
    pub(super) input_delay_max: i32,
    pub(super) input_delay_ping_start: i32,
    pub(super) update_fps: i32,
    pub(super) checksum_interval: i32,
    pub(super) rollback_window: i32,
    pub(super) input_hard_tolerance: i32,
    pub(super) input_redundancy: i32,
    pub(super) input_repeat_max_distance: i32,
    pub(super) session_start_timeout: i32,
    pub(super) time_correction_rate: i32,
    pub(super) min_time_correction_frames: i32,
    pub(super) min_offset_correction_diff: i32,
    pub(super) time_scale_min: i32,
    pub(super) time_scale_ping_min: i32,
    pub(super) time_scale_ping_max: i32,
    pub(super) checksum_cross_platform_determinism: bool,
    pub(super) input_fixed_size: i32,
}

impl SessionConfigV3 {
    pub(super) fn read(r: &mut BitReader<'_>) -> Option<Option<Self>> {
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

    pub(super) fn write(&self, w: &mut BitWriter) {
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

    pub(super) fn to_timing(&self) -> SessionTiming {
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
pub(super) fn encode_verified_tick_v3(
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
pub(super) struct SessionTiming {
    pub(super) player_count: i32,
    pub(super) update_fps: i32,
    pub(super) input_hard_tolerance: i32,
    pub(super) time_correction_rate: i32,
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

pub(super) type SessionConfigBits = (SessionTiming, Option<(Vec<u8>, usize)>);

/// Parses `DeterministicSessionConfig` for Quantum 1.2.x, advancing `r` by its exact
/// bit length and returning both the parsed timing parameters and the verbatim raw bits
/// so `SimulationStart` can echo the config bit-for-bit.
pub(super) fn read_session_config(
    r: &mut BitReader<'_>,
    protocol_version: &str,
) -> Option<SessionConfigBits> {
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

pub(super) fn encode_joined(confirmed: bool, slots: &[i32]) -> Vec<u8> {
    let mut w = BitWriter::new();
    w.write_u8(MSG_JOINED);
    w.write_bool(confirmed);
    w.write_i32s(Some(slots));
    w.finish()
}

pub(super) fn encode_session_config_request() -> Vec<u8> {
    let mut w = BitWriter::new();
    w.write_u8(MSG_SESSION_CONFIG);
    w.write_bool(true); // Requested = true
    w.write_bool(true); // Config is_null = true
    w.finish()
}

pub(super) fn encode_runtime_config_request() -> Vec<u8> {
    let mut w = BitWriter::new();
    w.write_u8(MSG_RUNTIME_CONFIG);
    w.write_bool(true); // Requested = true
    w.write_bytes(None); // Config = null
    w.finish()
}

pub(super) fn encode_simulation_start(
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

pub(super) fn encode_clock_correct(server_seconds: f64, server_time_scale: f64) -> Vec<u8> {
    let mut w = BitWriter::new();
    w.write_u8(MSG_CLOCK_CORRECT);
    w.write_f64(server_seconds);
    w.write_f64(server_time_scale);
    w.finish()
}

pub(super) fn encode_set_player_data(index: i32, data: Option<&[u8]>) -> Vec<u8> {
    let mut w = BitWriter::new();
    w.write_u8(MSG_SET_PLAYER_DATA);
    w.write_i32(index);
    w.write_bytes(data);
    w.finish()
}

pub(super) fn encode_frame_snapshot(
    tick: i32,
    total_size: i32,
    last: bool,
    data: Option<&[u8]>,
) -> Vec<u8> {
    let mut w = BitWriter::new();
    w.write_u8(MSG_FRAME_SNAPSHOT);
    w.write_i32(tick);
    w.write_i32(total_size);
    w.write_bool(last);
    w.write_bytes(data);
    w.finish()
}

pub(super) fn encode_simulation_start_v3(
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

pub(super) fn encode_frame_snapshot_request(reference_tick: i32) -> Vec<u8> {
    let mut w = BitWriter::new();
    w.write_u8(MSG_FRAME_SNAPSHOT_REQUEST);
    w.write_i32(reference_tick);
    w.finish()
}

pub(super) fn encode_add_player_failed(player_slot: i32, message: &str) -> Vec<u8> {
    let mut w = BitWriter::new();
    w.write_u8(MSG_ADD_PLAYER_FAILED);
    w.write_i32(player_slot);
    w.write_string(Some(message));
    w.finish()
}

pub(super) fn encode_remove_player_failed(player_slot: i32, message: &str) -> Vec<u8> {
    let mut w = BitWriter::new();
    w.write_u8(MSG_REMOVE_PLAYER_FAILED);
    w.write_i32(player_slot);
    w.write_string(Some(message));
    w.finish()
}
