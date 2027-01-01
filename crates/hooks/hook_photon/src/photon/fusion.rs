//! Photon Fusion's cloud plugin ("FusionPlugin"), the part Host / Server / Client games
//! need. A Fusion room asks Photon Cloud for the plugin; the plugin is actor 0 in the
//! room and speaks Fusion's protocol messages in event 100 (Fusion.Protocol, read from
//! the traffic of Fusion.Sockets / Fusion.Runtime 2.x clients):
//!
//! - every peer sends `Join` (request: game mode, Server or Client, flags); the plugin
//!   confirms it with a unique id and asks for the host's network config and every
//!   peer's addresses (`ReflexiveInfo`),
//! - `Start` tells the host to start and each client which actor is the host,
//! - each side's `ReflexiveInfo` (public and private address, from STUN) goes to the
//!   other, so a client connects straight to the host's LAN address, or else relays
//!   through the room (event 101, which the game server forwards like any event),
//! - the host's host-migration snapshots (`SnapshotType::Data`) are stored (bounded) and
//!   confirmed (`SnapshotType::Confirmation`); if the host leaves while a snapshot and
//!   remaining clients exist, the lowest remaining actor is elected new host and receives
//!   `HostMigration(Server)` + `Snapshot(Data)` while other clients receive
//!   `HostMigration(Client)`. Without a snapshot, leaving ends the session.
//!
//! Shared mode: there the plugin itself is the game's server. Every Shared peer is
//! confirmed (the first one asked for its network config, for the tick rate) and told
//! to `Start` with `ConnectToShared`; its Fusion connection then goes to actor 0 through
//! the room (event 101), where shared.rs serves it.
//!
//! The messages are a little-endian bit stream (Fusion's BitStream): values are written
//! low bit first at any bit offset, a string is a "null" bit then a 16-bit length and
//! UTF-8, a byte array a "present" bit then a 16-bit length and the bytes.

pub(super) use std::collections::HashMap;

/// Event code of protocol messages; data packets are 101 and need nothing from us.
pub const PROTOCOL_EVENT: u8 = 100;
pub const PLUGIN_NAME: &str = "FusionPlugin";

/// Matches `FusionPlugin` and versioned variants such as `FusionPlugin21`.
pub fn is_plugin_name(name: &str) -> bool {
    name == PLUGIN_NAME
        || name
            .strip_prefix(PLUGIN_NAME)
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";

pub(crate) fn push_hex_spaced(out: &mut String, b: &[u8], limit: usize) {
    for (i, &byte) in b.iter().take(limit).enumerate() {
        if i > 0 {
            out.push(' ');
        }
        if let Some(&hi) = HEX_LOWER.get((byte >> 4) as usize) {
            out.push(hi as char);
        }
        if let Some(&lo) = HEX_LOWER.get((byte & 0x0f) as usize) {
            out.push(lo as char);
        }
    }
    if b.len() > limit {
        out.push_str(" ...");
    }
}

pub(crate) fn hex_head(b: &[u8], limit: usize) -> String {
    use std::fmt::Write as _;
    let take = b.len().min(limit);
    let hex_len = if take == 0 { 0 } else { take * 3 - 1 };
    let dots_len = if b.len() > limit { 4 } else { 0 };
    let mut out = String::with_capacity(hex_len + dots_len + 24);
    let _ = write!(out, "{} bytes ", b.len());
    push_hex_spaced(&mut out, b, limit);
    out
}

#[derive(Default)]
pub struct BitWriter {
    pub data: Vec<u8>,
    bits: usize,
}

impl BitWriter {
    /// Bits written so far.
    pub fn bit_len(&self) -> usize {
        self.bits
    }
    /// Sets the bit cursor when truncating `data` in place.
    pub(super) fn set_bit_len(&mut self, bits: usize) {
        self.bits = bits;
    }
    pub fn bits(&mut self, value: u64, n: usize) {
        for i in 0..n {
            if self.bits.is_multiple_of(8) {
                self.data.push(0);
            }
            if i < 64
                && (value >> i) & 1 != 0
                && let Some(last) = self.data.last_mut()
            {
                *last |= 1 << (self.bits % 8);
            }
            self.bits += 1;
        }
    }
    pub fn u8(&mut self, v: u8) {
        self.bits(v as u64, 8);
    }
    pub fn u16(&mut self, v: u16) {
        self.bits(v as u64, 16);
    }
    pub fn u32(&mut self, v: u32) {
        self.bits(v as u64, 32);
    }
    pub fn u64(&mut self, v: u64) {
        self.bits(v, 64);
    }
    pub fn bool(&mut self, v: bool) {
        self.bits(v as u64, 1);
    }
    pub fn bytes(&mut self, b: &[u8]) {
        for x in b {
            self.u8(*x);
        }
    }
    /// `Serialize(ref byte[])`: present bit, 16-bit length, bytes.
    pub fn array(&mut self, b: Option<&[u8]>) {
        self.bool(b.is_some());
        if let Some(b) = b {
            self.u16(b.len() as u16);
            self.bytes(b);
        }
    }
    /// `Serialize(ref string)`: a *null* bit, 16-bit length, UTF-8.
    pub fn string(&mut self, s: Option<&str>) {
        self.bool(s.is_none());
        if let Some(s) = s {
            self.u16(s.len() as u16);
            self.bytes(s.as_bytes());
        }
    }
}

pub struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BitReader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        BitReader { data, pos: 0 }
    }
    pub fn left(&self) -> usize {
        self.data.len() * 8 - self.pos.min(self.data.len() * 8)
    }
    /// The bit position.
    pub fn pos(&self) -> usize {
        self.pos
    }
    pub fn seek(&mut self, pos: usize) {
        self.pos = pos;
    }
    /// The next `n` bits (at most 64), lowest first.
    pub fn bits(&mut self, n: usize) -> Option<u64> {
        if n > 64 || self.left() < n {
            return None;
        }
        let mut v = 0u64;
        for i in 0..n {
            let p = self.pos + i;
            if self.data.get(p / 8).is_some_and(|b| b >> (p % 8) & 1 != 0) {
                v |= 1 << i;
            }
        }
        self.pos += n;
        Some(v)
    }
    /// Passes over `n` bits, as many as they are.
    pub fn skip(&mut self, n: usize) -> Option<()> {
        if self.left() < n {
            return None;
        }
        self.pos += n;
        Some(())
    }
    pub fn u8(&mut self) -> Option<u8> {
        self.bits(8).map(|v| v as u8)
    }
    pub fn u16(&mut self) -> Option<u16> {
        self.bits(16).map(|v| v as u16)
    }
    pub fn u32(&mut self) -> Option<u32> {
        self.bits(32).map(|v| v as u32)
    }
    pub fn u64(&mut self) -> Option<u64> {
        self.bits(64)
    }
    pub fn bool(&mut self) -> Option<bool> {
        self.bits(1).map(|v| v != 0)
    }
    pub fn bytes(&mut self, n: usize) -> Option<Vec<u8>> {
        if self.left() < n.saturating_mul(8) {
            return None;
        }
        (0..n).map(|_| self.u8()).collect()
    }
    pub fn array(&mut self) -> Option<Option<Vec<u8>>> {
        if !self.bool()? {
            return Some(None);
        }
        let n = self.u16()? as usize;
        self.bytes(n).map(Some)
    }
    pub fn string(&mut self) -> Option<Option<String>> {
        if self.bool()? {
            return Some(None);
        }
        let n = self.u16()? as usize;
        self.bytes(n).map(|b| {
            Some(
                String::from_utf8(b)
                    .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()),
            )
        })
    }
}

/// The header every message starts with: protocol version (1..=10) and the Fusion
/// serialization version (major, minor, build) from version 2 on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Version {
    pub protocol: u8,
    pub fusion: (u32, u32, u32),
}

/// The newest protocol version spoken (Fusion 2.1's, V1_7_0). Versions 7 and up add
/// the player's index to `Join`, 9 and up two encryption keys (left empty here), 12 the
/// player counter (the highest player index given so far, kept for a rejoin).
pub const MAX_PROTOCOL: u8 = 12;
/// What Host mode peers are answered in: the version that mode was read from.
pub(super) const HOST_PROTOCOL: u8 = 6;

/// Message type ids (ProtocolSerializer).
pub mod kind {
    pub const JOIN: u8 = 1;
    pub const NETWORK_CONFIG: u8 = 2;
    pub const REFLEXIVE_INFO: u8 = 3;
    pub const DISCONNECT: u8 = 4;
    pub const START: u8 = 5;
    pub const SNAPSHOT: u8 = 6;
    pub const HOST_MIGRATION: u8 = 7;
    /// Fusion 2.1: a client's player and unique id, for the host to place its connection.
    pub const PLAYER_REF_MAPPING: u8 = 8;
    /// Fusion 2.1: a Shared mode peer asks for another master client.
    pub const CHANGE_MASTER_CLIENT: u8 = 9;
    /// Fusion 2.1: the plugin's keep-alive traffic settings.
    pub const DUMMY_TRAFFIC_SYNC: u8 = 10;
}

pub mod join_requests {
    pub const NETWORK_CONFIG: u32 = 2;
    pub const REFLEXIVE_INFO: u32 = 4;
    pub const DISABLE_NAT_PUNCH: u32 = 8;
}

pub mod start_requests {
    pub const CONNECT_TO_SHARED: u32 = 2;
    pub const WAIT_FOR_REFLEXIVE_INFO: u32 = 4;
}

/// SnapshotType values (`Fusion.Protocol.SnapshotType`).
pub mod snapshot_kind {
    pub const DATA: u8 = 1;
    pub const CONFIRMATION: u8 = 2;
    pub const CLEAR: u8 = 4;
}

/// Maximum stored host-migration snapshot payload size (matches `BitStream`'s u16 array length).
pub const MAX_SNAPSHOT_BYTES: usize = u16::MAX as usize;

/// Event code of Fusion's relayed connection packets.
pub const RELAY_EVENT: u8 = 101;

/// Game modes and peer modes in Join.
pub const CLIENT_SERVER: u8 = 1;
pub const SHARED: u8 = 2;
pub const PEER_SERVER: u8 = 1;
pub const PEER_CLIENT: u8 = 2;
/// DisconnectReason.
pub const INCOMPATIBLE_CONFIGURATION: u8 = 5;
pub const SERVER_ALREADY_IN_ROOM: u8 = 6;

#[derive(Clone, Debug, PartialEq)]
pub enum Body {
    /// `player_ref` (protocol 7 on): the player index the plugin gives the peer, which a
    /// Fusion 2 client takes as its own PlayerRef (-1 = none).
    /// `player_counter` (protocol 12 on): the highest player index given in the session.
    Join {
        kind: u8,
        game_mode: u8,
        peer_mode: u8,
        requests: u32,
        unique_id: Option<Vec<u8>>,
        player_ref: i32,
        player_counter: i32,
    },
    NetworkConfig {
        kind: u8,
        config: Option<String>,
    },
    ReflexiveInfo {
        actor: i32,
        public: [u64; 3],
        private: [u64; 3],
        nat: u8,
        unique_id: Option<Vec<u8>>,
    },
    Disconnect {
        reason: u8,
    },
    Start {
        remote_server: i32,
        requests: u32,
    },
    Snapshot {
        tick: i32,
        network_id: u32,
        kind: u8,
        size: i32,
        crc: u64,
        data: Option<Vec<u8>>,
    },
    HostMigration {
        peer_mode: u8,
    },
    PlayerRefMapping {
        actor: i32,
        player_ref: i32,
        unique_id: Option<Vec<u8>>,
    },
    ChangeMasterClient {
        candidate: i32,
    },
    DummyTrafficSync {
        interval: i32,
        size: i32,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub version: Version,
    pub body: Body,
    pub custom: Option<String>,
}

impl Message {
    pub fn new(version: Version, body: Body) -> Message {
        Message {
            version,
            body,
            custom: Some(String::new()),
        }
    }

    fn type_id(&self) -> u8 {
        match self.body {
            Body::Join { .. } => kind::JOIN,
            Body::NetworkConfig { .. } => kind::NETWORK_CONFIG,
            Body::ReflexiveInfo { .. } => kind::REFLEXIVE_INFO,
            Body::Disconnect { .. } => kind::DISCONNECT,
            Body::Start { .. } => kind::START,
            Body::Snapshot { .. } => kind::SNAPSHOT,
            Body::HostMigration { .. } => kind::HOST_MIGRATION,
            Body::PlayerRefMapping { .. } => kind::PLAYER_REF_MAPPING,
            Body::ChangeMasterClient { .. } => kind::CHANGE_MASTER_CLIENT,
            Body::DummyTrafficSync { .. } => kind::DUMMY_TRAFFIC_SYNC,
        }
    }

    pub fn write(&self, w: &mut BitWriter) {
        let v = self.version.protocol.min(MAX_PROTOCOL);
        w.u8(self.type_id());
        w.u8(v);
        if v >= 2 {
            let (a, b, c) = self.version.fusion;
            w.u32(a);
            w.u32(b);
            w.u32(c);
        }
        match &self.body {
            Body::Join {
                kind,
                game_mode,
                peer_mode,
                requests,
                unique_id,
                player_ref,
                player_counter,
            } => {
                w.u8(*kind);
                w.u8(*game_mode);
                w.u8(*peer_mode);
                w.u32(*requests);
                if v >= 6 {
                    w.array(unique_id.as_deref());
                }
                if v >= 7 {
                    w.u32(*player_ref as u32);
                }
                if v >= 9 {
                    w.array(None);
                    w.array(None);
                }
                if v >= 12 {
                    w.u32(*player_counter as u32);
                }
            }
            Body::NetworkConfig { kind, config } => {
                w.u8(*kind);
                w.string(config.as_deref());
            }
            Body::ReflexiveInfo {
                actor,
                public,
                private,
                nat,
                unique_id,
            } => {
                w.u32(*actor as u32);
                for b in public.iter().chain(private) {
                    w.u64(*b);
                }
                if v >= 4 {
                    w.u8(*nat);
                }
                if v >= 6 {
                    w.array(unique_id.as_deref());
                }
            }
            Body::Disconnect { reason } => {
                if v >= 2 {
                    w.u8(*reason);
                } else {
                    w.string(Some(
                        DISCONNECT_NAMES
                            .get(*reason as usize)
                            .copied()
                            .unwrap_or("Error"),
                    ));
                }
            }
            Body::Start {
                remote_server,
                requests,
            } => {
                w.u32(*remote_server as u32);
                w.u32(*requests);
            }
            Body::Snapshot {
                tick,
                network_id,
                kind,
                size,
                crc,
                data,
            } => {
                w.u32(*tick as u32);
                w.u32(*network_id);
                w.u8(*kind);
                w.u32(*size as u32);
                w.u64(*crc);
                w.u32(data.as_ref().map_or(0, |d| d.len()) as u32);
                w.array(data.as_deref());
            }
            Body::HostMigration { peer_mode } => w.u8(*peer_mode),
            Body::PlayerRefMapping {
                actor,
                player_ref,
                unique_id,
            } => {
                w.u32(*actor as u32);
                w.u32(*player_ref as u32);
                w.array(unique_id.as_deref());
            }
            Body::ChangeMasterClient { candidate } => w.u32(*candidate as u32),
            Body::DummyTrafficSync { interval, size } => {
                w.u32(*interval as u32);
                w.u32(*size as u32);
            }
        }
        if v >= 3 {
            w.string(self.custom.as_deref());
        }
    }

    fn read(r: &mut BitReader) -> Option<Message> {
        Self::read_raw(r).ok().map(|(m, _)| m)
    }

    /// Reads one message, returning `(message, raw_protocol)` or `(id, raw_protocol)` on failure
    /// so callers can log newer protocol versions and unparsed payloads without losing them.
    fn read_raw(r: &mut BitReader) -> Result<(Message, u8), (Option<u8>, Option<u8>)> {
        let id = r.u8().ok_or((None, None))?;
        let raw_protocol = r.u8().ok_or((Some(id), None))?;
        let err = || (Some(id), Some(raw_protocol));
        let protocol = raw_protocol.min(MAX_PROTOCOL);
        let fusion = if protocol >= 2 {
            (
                r.u32().ok_or_else(err)?,
                r.u32().ok_or_else(err)?,
                r.u32().ok_or_else(err)?,
            )
        } else {
            (0, 0, 0)
        };
        let v = protocol;
        let body = match id {
            kind::JOIN => {
                let (kind, game_mode, peer_mode, requests) = (
                    r.u8().ok_or_else(err)?,
                    r.u8().ok_or_else(err)?,
                    r.u8().ok_or_else(err)?,
                    r.u32().ok_or_else(err)?,
                );
                let unique_id = if v >= 6 {
                    r.array().ok_or_else(err)?
                } else {
                    None
                };
                let player_ref = if v >= 7 {
                    r.u32().ok_or_else(err)? as i32
                } else {
                    -1
                };
                if v >= 9 {
                    r.array().ok_or_else(err)?;
                    r.array().ok_or_else(err)?;
                }
                let player_counter = if v >= 12 {
                    r.u32().ok_or_else(err)? as i32
                } else {
                    0
                };
                Body::Join {
                    kind,
                    game_mode,
                    peer_mode,
                    requests,
                    unique_id,
                    player_ref,
                    player_counter,
                }
            }
            kind::NETWORK_CONFIG => Body::NetworkConfig {
                kind: r.u8().ok_or_else(err)?,
                config: r.string().ok_or_else(err)?,
            },
            kind::REFLEXIVE_INFO => {
                let actor = r.u32().ok_or_else(err)? as i32;
                let public = [
                    r.u64().ok_or_else(err)?,
                    r.u64().ok_or_else(err)?,
                    r.u64().ok_or_else(err)?,
                ];
                let private = [
                    r.u64().ok_or_else(err)?,
                    r.u64().ok_or_else(err)?,
                    r.u64().ok_or_else(err)?,
                ];
                let nat = if v >= 4 { r.u8().ok_or_else(err)? } else { 4 };
                let unique_id = if v >= 6 {
                    r.array().ok_or_else(err)?
                } else {
                    None
                };
                Body::ReflexiveInfo {
                    actor,
                    public,
                    private,
                    nat,
                    unique_id,
                }
            }
            kind::DISCONNECT => {
                if v >= 2 {
                    Body::Disconnect {
                        reason: r.u8().ok_or_else(err)?,
                    }
                } else {
                    let s = r.string().ok_or_else(err)?.unwrap_or_default();
                    Body::Disconnect {
                        reason: DISCONNECT_NAMES.iter().position(|n| *n == s).unwrap_or(7) as u8,
                    }
                }
            }
            kind::START => Body::Start {
                remote_server: r.u32().ok_or_else(err)? as i32,
                requests: r.u32().ok_or_else(err)?,
            },
            kind::SNAPSHOT => {
                let tick = r.u32().ok_or_else(err)? as i32;
                let network_id = r.u32().ok_or_else(err)?;
                let kind = r.u8().ok_or_else(err)?;
                let size = r.u32().ok_or_else(err)? as i32;
                let crc = r.u64().ok_or_else(err)?;
                let _len = r.u32().ok_or_else(err)?;
                let data = r.array().ok_or_else(err)?;
                Body::Snapshot {
                    tick,
                    network_id,
                    kind,
                    size,
                    crc,
                    data,
                }
            }
            kind::HOST_MIGRATION => Body::HostMigration {
                peer_mode: r.u8().ok_or_else(err)?,
            },
            kind::PLAYER_REF_MAPPING => Body::PlayerRefMapping {
                actor: r.u32().ok_or_else(err)? as i32,
                player_ref: r.u32().ok_or_else(err)? as i32,
                unique_id: r.array().ok_or_else(err)?,
            },
            kind::CHANGE_MASTER_CLIENT => Body::ChangeMasterClient {
                candidate: r.u32().ok_or_else(err)? as i32,
            },
            kind::DUMMY_TRAFFIC_SYNC => Body::DummyTrafficSync {
                interval: r.u32().ok_or_else(err)? as i32,
                size: r.u32().ok_or_else(err)? as i32,
            },
            _ => return Err(err()),
        };
        let custom = if v >= 3 {
            r.string().ok_or_else(err)?
        } else {
            Some(String::new())
        };
        Ok((
            Message {
                version: Version { protocol, fusion },
                body,
                custom,
            },
            raw_protocol,
        ))
    }
}

pub(super) const DISCONNECT_NAMES: [&str; 8] = [
    "None",
    "ServerLogic",
    "InvalidEventCode",
    "InvalidJoinMsgType",
    "InvalidJoinGameMode",
    "IncompatibleConfiguration",
    "ServerAlreadyInRoom",
    "Error",
];

/// All messages in one event's data (Fusion packs several back to back).
pub fn decode(data: &[u8]) -> Vec<Message> {
    let mut r = BitReader::new(data);
    let mut out = Vec::new();
    while r.left() >= 8 {
        match Message::read(&mut r) {
            Some(m) => out.push(m),
            None => break,
        }
    }
    out
}

pub fn encode(m: &Message) -> Vec<u8> {
    let mut w = BitWriter::default();
    m.write(&mut w);
    w.data
}

mod plugin;
mod shared_server;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_plugin;

pub use plugin::Plugin;
pub use shared_server::Out;
