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

mod codec;
mod protocol;
#[cfg(test)]
mod tests;

pub use codec::{
    Probe, TickInput, decode_inputs, decode_inputs_v3, encode_inputs, probe_event_100,
};
use codec::{
    SessionConfigV3, SessionTiming, encode_clock_correct, encode_frame_snapshot_request,
    encode_runtime_config_request, encode_session_config_request, encode_simulation_start,
    encode_simulation_start_v3, encode_verified_tick_v3,
};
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
    let b = name.as_bytes();
    b.windows(7).any(|w| w.eq_ignore_ascii_case(b"quantum"))
        || b.windows(13)
            .any(|w| w.eq_ignore_ascii_case(b"deterministic"))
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
                for (&actor, peer) in &self.peers {
                    if peer.started {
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

    fn handle_inputs(&mut self, sender: i32, bytes: &[u8], now: i64) -> Out {
        let fixed_size = (self.mode == ProtocolMode::V3).then(|| self.v3_input_fixed_size());
        let Some(peer) = self.peers.get(&sender) else {
            return Vec::new();
        };
        let owned_slots = &peer.slots;
        let inputs = match fixed_size {
            Some(sz) => decode_inputs_v3(bytes, sz),
            None => decode_inputs(bytes),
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
        let Some(map) = self.pending_inputs.get(&tick) else {
            return false;
        };
        let mut any_active = false;
        for peer in self.peers.values() {
            if peer.started && !peer.waiting_for_snapshot {
                for slot in &peer.slots {
                    any_active = true;
                    if !map.contains_key(slot) {
                        return false;
                    }
                }
            }
        }
        any_active
    }

    fn emit_verified_tick(&mut self, tick: i32, now: i64, out: &mut Out) {
        let mut received = self.pending_inputs.remove(&tick).unwrap_or_default();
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
                let mut entry = if let Some(inp) = received.remove(&slot) {
                    inp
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

        let used_slots = self
            .peers
            .values()
            .flat_map(|p| p.slots.iter().copied())
            .max()
            .map_or(0, |s| s + 1);
        let total_slots = self
            .timing
            .player_count
            .max(used_slots)
            .clamp(1, MAX_SLOTS as i32);
        let mut active_mask = 0u64;
        for peer in self.peers.values() {
            if peer.started {
                for &slot in &peer.slots {
                    if (0..MAX_SLOTS as i32).contains(&slot) {
                        active_mask |= 1u64 << slot;
                    }
                }
            }
        }

        let mut verified = Vec::with_capacity(total_slots as usize);
        for slot in 0..total_slots {
            if let Some(inp) = received.remove(&slot) {
                verified.push(inp);
            } else if (active_mask & (1u64 << slot)) != 0 {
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
