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

use std::collections::HashMap;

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

fn hex_head(b: &[u8], limit: usize) -> String {
    let hex: Vec<String> = b.iter().take(limit).map(|x| format!("{x:02x}")).collect();
    format!(
        "{} bytes {}{}",
        b.len(),
        hex.join(" "),
        if b.len() > limit { " ..." } else { "" }
    )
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
            if self.data[p / 8] >> (p % 8) & 1 != 0 {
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
        self.bytes(n)
            .map(|b| Some(String::from_utf8_lossy(&b).into_owned()))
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
const HOST_PROTOCOL: u8 = 6;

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

const DISCONNECT_NAMES: [&str; 8] = [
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

struct Peer {
    server: bool,
    unique_id: [u8; 8],
    version: Version,
    started: bool,
    reflexive: Option<Body>,
    /// This client still waits for the host's addresses.
    wants_host_info: bool,
    /// Waiting for this peer's post-host-migration `Join` before sending `Start` or mappings.
    awaiting_rejoin: bool,
    /// Shared mode: the player index given in its Join.
    player: Option<usize>,
}

/// Latest host-migration snapshot uploaded by the active host.
#[derive(Clone, Debug, PartialEq)]
struct StoredSnapshot {
    tick: i32,
    network_id: u32,
    size: i32,
    crc: u64,
    data: Vec<u8>,
}

/// Room topology for a Fusion session: unassigned until the first peer joins, then
/// either Client-Server (with an active, migrating, or departed host) or Shared mode.
#[derive(Default)]
enum RoomTopology {
    #[default]
    Unassigned,
    /// Client-server room with an active host actor.
    Host(i32),
    /// Host left with a stored snapshot and remaining clients: `new_host` was sent
    /// `HostMigration(Server)` + `Snapshot(Data)` and other clients received
    /// `HostMigration(Client)`. Promotes to `Host(new_host)` when `new_host` joins as server.
    Migrating { new_host: i32 },
    /// The host's actor once it left without host migration: no other peer may claim to
    /// be its host; the same actor coming back (a rejoin within PlayerTTL) may.
    HostLeft(i32),
    /// Shared mode: PeerParty's Fusion server, spawned lazily from the first relayed packet on.
    Shared { server: Option<Box<SharedServer>> },
}

impl RoomTopology {
    fn host(&self) -> Option<i32> {
        match *self {
            RoomTopology::Host(h) => Some(h),
            _ => None,
        }
    }

    fn is_shared(&self) -> bool {
        matches!(self, RoomTopology::Shared { .. })
    }

    fn shared_server(&self) -> Option<&SharedServer> {
        match self {
            RoomTopology::Shared { server } => server.as_deref(),
            _ => None,
        }
    }

    fn shared_server_mut(&mut self) -> Option<&mut SharedServer> {
        match self {
            RoomTopology::Shared { server } => server.as_deref_mut(),
            _ => None,
        }
    }
}

/// The plugin of one room.
#[derive(Default)]
pub struct Plugin {
    peers: HashMap<i32, Peer>,
    topology: RoomTopology,
    /// High-water mark of player indices assigned in this session (monotonic).
    player_counter: i32,
    /// The host's network config, as it sent it (Shared mode: the first peer's).
    config: Option<String>,
    /// Latest host-migration snapshot uploaded by the current host (bounded by `MAX_SNAPSHOT_BYTES`).
    snapshot: Option<StoredSnapshot>,
    /// Fusion 2 Shared: the session's relayed packets, whole (capture.rs below).
    capture: Option<Capture>,
    /// The plugin name the room asked for (None = `PLUGIN_NAME`).
    plugin_name: Option<String>,
    /// Fusion 2.1 Shared mode: the actor a peer asked to make master client, for the
    /// room to apply (server.rs).
    master_request: Option<i32>,
}

/// The Shared server for the session's Fusion version.
enum SharedServer {
    /// Fusion 1 and 2.0.
    Classic(super::shared::Server),
    /// Fusion 2.1 and later.
    V21(super::shared::v21::Server),
}

impl SharedServer {
    fn reserve(&mut self, actor: i32, player: usize) {
        match self {
            SharedServer::Classic(s) => s.reserve(actor, player),
            SharedServer::V21(s) => s.reserve(actor, player),
        }
    }
    fn packet(&mut self, actor: i32, data: &[u8], now: i64, master: i32) -> Out {
        match self {
            SharedServer::Classic(s) => s.packet(actor, data, now, master),
            SharedServer::V21(s) => s.packet(actor, data, now, master),
        }
    }
    fn tick(&mut self, now: i64) -> Out {
        match self {
            SharedServer::Classic(s) => s.tick(now),
            SharedServer::V21(s) => s.tick(now),
        }
    }
    fn next_tick(&self, now: i64) -> i64 {
        match self {
            SharedServer::Classic(s) => s.next_tick(now),
            SharedServer::V21(s) => s.next_tick(now),
        }
    }
    fn players(&self) -> usize {
        match self {
            SharedServer::Classic(s) => s.players(),
            SharedServer::V21(s) => s.players(),
        }
    }
    fn left(&mut self, actor: i32) {
        match self {
            SharedServer::Classic(s) => s.left(actor),
            SharedServer::V21(s) => s.left(actor),
        }
    }
    fn log(&mut self) -> &mut Vec<String> {
        match self {
            SharedServer::Classic(s) => &mut s.log,
            SharedServer::V21(s) => &mut s.log,
        }
    }
}

/// The first player index the plugin gives: Fusion 2.1's plugin never gives 0 (its
/// Join confirmation checks `PlayerRef > 0`); earlier versions start at 0.
fn first_player(v: Version) -> usize {
    if v.fusion >= (2, 1, 0) { 1 } else { 0 }
}

/// A Fusion 2 Shared session's relayed packets, whole, for finding where a client reads
/// them differently from PeerParty's server (its layout is read from Fusion's client
/// code, not documented, and a client that misreads one packet says so only in its
/// Unity log, far from the cause). `<log dir>/fusion2-<pid>-<n>.bin`: `PPFUSION1` and a
/// newline, then per packet the ms since the capture began (u32), from and to actors (i32), the
/// length (u32) and the bytes, all little-endian; it stops at 64 MB.
struct Capture {
    w: std::io::BufWriter<std::fs::File>,
    start: i64,
    bytes: u64,
}

const CAPTURE_MAX: u64 = 64 << 20;

impl Capture {
    fn open(now: i64, log: &mut Vec<String>) -> Option<Capture> {
        use std::io::Write;
        let cfg = &crate::config::HookConfig::global().log;
        if !cfg.photon_trace {
            return None;
        }
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let dir = cfg.log_dir.clone()?;
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = dir.join(format!("fusion2-{}-{n}.bin", std::process::id()));
        let mut w = std::io::BufWriter::new(std::fs::File::create(&path).ok()?);
        w.write_all(b"PPFUSION1\n").ok()?;
        log.push(format!(
            "photon: Fusion 2 Shared: the session's Fusion packets go whole to {}",
            path.display()
        ));
        Some(Capture {
            w,
            start: now,
            bytes: 0,
        })
    }

    /// False once full (the capture stops).
    fn record(&mut self, now: i64, from: i32, to: i32, data: &[u8]) -> bool {
        use std::io::Write;
        if self.bytes >= CAPTURE_MAX {
            return false;
        }
        self.bytes += 16 + data.len() as u64;
        let ms = (now - self.start).clamp(0, u32::MAX as i64) as u32;
        let mut h = [0u8; 16];
        h[0..4].copy_from_slice(&ms.to_le_bytes());
        h[4..8].copy_from_slice(&from.to_le_bytes());
        h[8..12].copy_from_slice(&to.to_le_bytes());
        h[12..16].copy_from_slice(&(data.len() as u32).to_le_bytes());
        let ok = self.w.write_all(&h).is_ok() && self.w.write_all(data).is_ok();
        ok && self.bytes < CAPTURE_MAX
    }

    fn records(&mut self, now: i64, out: &Out, log: &mut Vec<String>) -> bool {
        use std::io::Write;
        for (to, p) in out {
            if !self.record(now, 0, *to, p) {
                let _ = self.w.flush();
                log.push("photon: Fusion 2 Shared: packet capture stopped (64 MB)".into());
                return false;
            }
        }
        let _ = self.w.flush();
        true
    }
}

/// What the plugin sends: (actor, message bytes), and lines for the log.
pub type Out = Vec<(i32, Vec<u8>)>;

impl Plugin {
    pub fn with_name(name: String) -> Plugin {
        Plugin {
            plugin_name: Some(name),
            ..Plugin::default()
        }
    }

    fn plugin_name(&self) -> &str {
        self.plugin_name.as_deref().unwrap_or(PLUGIN_NAME)
    }

    /// A protocol event from `sender` addressed to the plugin.
    pub fn handle(
        &mut self,
        sender: i32,
        data: &[u8],
        unique: impl Fn() -> [u8; 8],
        log: &mut Vec<String>,
    ) -> Out {
        let mut out = Out::new();
        let mut r = BitReader::new(data);
        while r.left() >= 8 {
            let start = r.pos();
            match Message::read_raw(&mut r) {
                Ok((m, raw_protocol)) => {
                    if raw_protocol > MAX_PROTOCOL {
                        let (a, b, c) = m.version.fusion;
                        log.push(format!(
                            "gap: photon Fusion event 100 from actor {sender} uses protocol {raw_protocol} (Fusion {a}.{b}.{c}, plugin '{}'), clamped to {MAX_PROTOCOL}; raw {}",
                            self.plugin_name(),
                            hex_head(data, 256)
                        ));
                    }
                    self.message(sender, m, &unique, &mut out, log);
                }
                Err((id, proto)) => {
                    log.push(format!(
                        "gap: photon Fusion event 100 from actor {sender} stopped at bit {start}/{} (id={id:?}, protocol={proto:?}, plugin '{}'); raw {}",
                        data.len() * 8,
                        self.plugin_name(),
                        hex_head(data, 256)
                    ));
                    break;
                }
            }
        }
        out
    }

    fn message(
        &mut self,
        sender: i32,
        m: Message,
        unique: &impl Fn() -> [u8; 8],
        out: &mut Out,
        log: &mut Vec<String>,
    ) {
        // Shared peers are answered in their own protocol (a Fusion 2 client takes its
        // PlayerRef from the Join that confirms it); Host mode ones in the one it was read from.
        let type_id = m.type_id();
        let shared_v = m.version;
        let v = Version {
            protocol: m.version.protocol.min(HOST_PROTOCOL),
            ..m.version
        };
        match m.body {
            Body::Join {
                kind: 1,
                game_mode,
                peer_mode,
                requests,
                ..
            } => {
                if game_mode == SHARED
                    && matches!(
                        self.topology,
                        RoomTopology::Unassigned | RoomTopology::Shared { .. }
                    )
                {
                    if matches!(self.topology, RoomTopology::Unassigned) {
                        self.topology = RoomTopology::Shared { server: None };
                    }
                    let id = unique();
                    // The first peer's config gives the session's tick rate.
                    let was_server = self.peers.get(&sender).is_some_and(|p| p.server);
                    let first = was_server
                        || (self.config.is_none() && !self.peers.values().any(|p| p.server));
                    let asks = if first && self.config.is_none() {
                        join_requests::NETWORK_CONFIG
                    } else {
                        0
                    };
                    // Each peer's player index, kept for an actor that joins again: its Fusion
                    // connection to the Shared server gets the same one.
                    let player = self.player_for(sender, shared_v);
                    self.peers.insert(
                        sender,
                        Peer {
                            server: first,
                            unique_id: id,
                            version: shared_v,
                            started: true,
                            reflexive: None,
                            wants_host_info: false,
                            awaiting_rejoin: false,
                            player: Some(player),
                        },
                    );
                    if let Some(s) = self.topology.shared_server_mut() {
                        s.reserve(sender, player);
                    }
                    let (a, b, c) = shared_v.fusion;
                    log.push(format!(
                        "photon: Fusion Shared peer joined as actor {sender} (Fusion {a}.{b}.{c}, protocol {}): player {player}{}",
                        shared_v.protocol,
                        if shared_v.protocol >= 7 { "" } else { " (said only by its connection: this protocol's Join has no player)" }
                    ));
                    let confirm = Body::Join {
                        kind: 2,
                        game_mode,
                        peer_mode,
                        requests: asks | (requests & join_requests::DISABLE_NAT_PUNCH),
                        unique_id: Some(id.to_vec()),
                        player_ref: player as i32,
                        player_counter: self.player_counter(),
                    };
                    out.push((sender, encode(&Message::new(shared_v, confirm))));
                    let start = Body::Start {
                        remote_server: 0,
                        requests: start_requests::CONNECT_TO_SHARED,
                    };
                    out.push((sender, encode(&Message::new(shared_v, start))));
                    return;
                }
                if game_mode != CLIENT_SERVER || self.topology.is_shared() {
                    log.push(format!(
                        "photon: Fusion room mixes Host and Shared modes; refusing actor {sender}"
                    ));
                    out.push((
                        sender,
                        encode(&Message::new(
                            shared_v,
                            Body::Disconnect {
                                reason: INCOMPATIBLE_CONFIGURATION,
                            },
                        )),
                    ));
                    return;
                }
                let server = peer_mode == PEER_SERVER;
                if server
                    && let RoomTopology::HostLeft(prev) = self.topology
                    && prev != sender
                {
                    log.push(format!("photon: Fusion room's host (actor {prev}) left; refusing actor {sender} as a new host"));
                    out.push((
                        sender,
                        encode(&Message::new(
                            shared_v,
                            Body::Disconnect {
                                reason: SERVER_ALREADY_IN_ROOM,
                            },
                        )),
                    ));
                    return;
                }
                if server
                    && let RoomTopology::Host(host) = self.topology
                    && host != sender
                {
                    log.push(format!("photon: Fusion room already has a host (actor {host}); refusing actor {sender}"));
                    out.push((
                        sender,
                        encode(&Message::new(
                            shared_v,
                            Body::Disconnect {
                                reason: SERVER_ALREADY_IN_ROOM,
                            },
                        )),
                    ));
                    return;
                }
                if server
                    && let RoomTopology::Migrating { new_host } = self.topology
                    && new_host != sender
                {
                    log.push(format!("photon: Fusion host migration elected actor {new_host}; refusing actor {sender} as host"));
                    out.push((
                        sender,
                        encode(&Message::new(
                            shared_v,
                            Body::Disconnect {
                                reason: SERVER_ALREADY_IN_ROOM,
                            },
                        )),
                    ));
                    return;
                }
                let id = unique();
                let mut asks = join_requests::REFLEXIVE_INFO;
                if server {
                    asks |= join_requests::NETWORK_CONFIG;
                    self.topology = RoomTopology::Host(sender);
                }
                // Fusion protocol 8+ (late 2.0.x and 2.1+) takes every peer's own PlayerRef
                // from its Join confirmation (the host's too), and its host places each
                // client's connection by the player the plugin mapped to its unique id:
                // those peers are answered in their own protocol, with a player each.
                let modern = shared_v.protocol >= 8;
                let v = if modern { shared_v } else { v };
                let player = modern.then(|| self.player_for(sender, shared_v));
                self.peers.insert(
                    sender,
                    Peer {
                        server,
                        unique_id: id,
                        version: v,
                        started: false,
                        reflexive: None,
                        wants_host_info: false,
                        awaiting_rejoin: false,
                        player,
                    },
                );
                log.push(format!(
                    "photon: Fusion {} joined as actor {sender}{}",
                    if server { "host" } else { "client" },
                    player.map_or(String::new(), |p| format!(
                        " (Fusion {}.{}.{}, protocol {}): player {p}",
                        v.fusion.0, v.fusion.1, v.fusion.2, v.protocol
                    ))
                ));
                let confirm = Body::Join {
                    kind: 2,
                    game_mode,
                    peer_mode,
                    requests: asks | (requests & join_requests::DISABLE_NAT_PUNCH),
                    unique_id: Some(id.to_vec()),
                    player_ref: player.map_or(-1, |p| p as i32),
                    player_counter: self.player_counter(),
                };
                out.push((sender, encode(&Message::new(v, confirm))));
                if server {
                    // The clients already here, for the host to place their connections.
                    let mapped: Vec<i32> = self
                        .peers
                        .iter()
                        .filter(|(a, p)| {
                            **a != sender && !p.server && !p.awaiting_rejoin && p.player.is_some()
                        })
                        .map(|(a, _)| *a)
                        .collect();
                    for a in mapped {
                        self.send_mapping(a, out);
                    }
                    self.start(sender, out);
                    // Clients that joined before the host start now, and any reflexive
                    // addresses they already reported go to the host.
                    let waiting: Vec<i32> = self
                        .peers
                        .iter()
                        .filter(|(_, p)| !p.server && !p.awaiting_rejoin && !p.started)
                        .map(|(a, _)| *a)
                        .collect();
                    for a in waiting {
                        self.start(a, out);
                    }
                    for info in self
                        .peers
                        .values()
                        .filter(|p| !p.server && !p.awaiting_rejoin)
                        .filter_map(|p| p.reflexive.clone())
                    {
                        out.push((sender, encode(&Message::new(v, info))));
                    }
                } else if self.topology.host().is_some() {
                    self.send_mapping(sender, out);
                    self.start(sender, out);
                }
            }
            Body::NetworkConfig { config, .. } => {
                if crate::config::HookConfig::global().log.photon_trace
                    && let Some(cfg) = config.as_deref()
                    && (self.plugin_name() != PLUGIN_NAME || m.version.fusion >= (2, 1, 0))
                {
                    let (a, b, c) = m.version.fusion;
                    let flat: String = cfg
                        .chars()
                        .take(4096)
                        .map(|ch| if ch == '\r' || ch == '\n' { ' ' } else { ch })
                        .collect();
                    log.push(format!(
                        "photon: Fusion NetworkConfig from actor {sender} (Fusion {a}.{b}.{c}, plugin '{}', {} chars): {flat}{}",
                        self.plugin_name(),
                        cfg.len(),
                        if cfg.chars().count() > 4096 { " ..." } else { "" }
                    ));
                }
                let shared_first =
                    self.topology.is_shared() && self.peers.get(&sender).is_some_and(|p| p.server);
                if self.topology.host() == Some(sender) || (shared_first && self.config.is_none()) {
                    self.config = config;
                }
            }
            Body::ReflexiveInfo {
                public,
                private,
                nat,
                ..
            } => {
                let Some(p) = self.peers.get_mut(&sender) else {
                    return;
                };
                if p.awaiting_rejoin {
                    return;
                }
                let info = Body::ReflexiveInfo {
                    actor: sender,
                    public,
                    private,
                    nat,
                    unique_id: Some(p.unique_id.to_vec()),
                };
                p.reflexive = Some(info.clone());
                if p.server {
                    // Clients waiting for the host's addresses get them now.
                    let waiting: Vec<i32> = self
                        .peers
                        .iter()
                        .filter(|(_, c)| !c.awaiting_rejoin && c.wants_host_info)
                        .map(|(a, _)| *a)
                        .collect();
                    for a in waiting {
                        self.send_host_info(a, out);
                    }
                } else {
                    p.wants_host_info = true;
                    if let Some(h) = self.topology.host() {
                        let hv = self.peers[&h].version;
                        out.push((h, encode(&Message::new(hv, info))));
                    }
                    self.send_host_info(sender, out);
                }
            }
            Body::Snapshot {
                tick,
                network_id,
                kind,
                size,
                crc,
                data,
            } => {
                if self.topology.host() != Some(sender) {
                    return;
                }
                match kind {
                    snapshot_kind::DATA => {
                        if let Some(bytes) = data {
                            if bytes.len() > MAX_SNAPSHOT_BYTES {
                                log.push(format!(
                                    "photon: Fusion host snapshot at tick {tick} exceeds {MAX_SNAPSHOT_BYTES} bytes ({}), ignoring",
                                    bytes.len()
                                ));
                            } else if !bytes.is_empty()
                                && self.snapshot.as_ref().is_none_or(|prev| tick >= prev.tick)
                            {
                                self.snapshot = Some(StoredSnapshot {
                                    tick,
                                    network_id,
                                    size,
                                    crc,
                                    data: bytes,
                                });
                            }
                        }
                        let sv = self.peers.get(&sender).map_or(shared_v, |p| p.version);
                        let confirm = Body::Snapshot {
                            tick,
                            network_id,
                            kind: snapshot_kind::CONFIRMATION,
                            size: 0,
                            crc: 0,
                            data: None,
                        };
                        out.push((sender, encode(&Message::new(sv, confirm))));
                    }
                    snapshot_kind::CLEAR => {
                        self.snapshot = None;
                        log.push(format!(
                            "photon: Fusion host (actor {sender}) cleared host-migration snapshot"
                        ));
                    }
                    _ => {}
                }
            }
            Body::ChangeMasterClient { candidate } if self.topology.is_shared() => {
                log.push(format!("photon: Fusion Shared actor {sender} asks for actor {candidate} as the master client"));
                self.master_request = Some(candidate);
            }
            _ => {
                let (a, b, c) = m.version.fusion;
                log.push(format!(
                    "gap: photon Fusion unhandled event 100 message from actor {sender} (type {type_id}, protocol {}, Fusion {a}.{b}.{c}, plugin '{}')",
                    m.version.protocol,
                    self.plugin_name()
                ));
            }
        }
    }

    /// A peer's player index: the one it had (an actor that joins again keeps it), else
    /// the lowest free one.
    fn player_for(&mut self, actor: i32, v: Version) -> usize {
        let p = match self.peers.get(&actor).and_then(|p| p.player) {
            Some(p) => p,
            None => (first_player(v)..)
                .find(|i| !self.peers.values().any(|p| p.player == Some(*i)))
                .unwrap_or_else(|| first_player(v)),
        };
        self.player_counter = self.player_counter.max(p as i32);
        p
    }

    /// The highest player index given so far (Join's player counter, protocol 12).
    fn player_counter(&self) -> i32 {
        self.player_counter
    }

    /// Fusion 2.1 Host mode: tells the host which player a client is (by its actor and
    /// unique id), before the client's connection reaches it.
    fn send_mapping(&self, client: i32, out: &mut Out) {
        let Some(host) = self.topology.host() else {
            return;
        };
        let Some(h) = self.peers.get(&host) else {
            return;
        };
        if h.version.protocol < 8 {
            return;
        }
        let Some(c) = self.peers.get(&client) else {
            return;
        };
        let Some(player) = c.player else { return };
        let m = Body::PlayerRefMapping {
            actor: client,
            player_ref: player as i32,
            unique_id: Some(c.unique_id.to_vec()),
        };
        out.push((host, encode(&Message::new(h.version, m))));
    }

    /// The master client a Shared mode peer asked for (once).
    pub fn take_master_request(&mut self) -> Option<i32> {
        self.master_request.take()
    }

    fn start(&mut self, actor: i32, out: &mut Out) {
        let Some(host) = self.topology.host() else {
            return;
        };
        let Some(p) = self.peers.get_mut(&actor) else {
            return;
        };
        p.started = true;
        let requests = if p.server {
            0
        } else {
            start_requests::WAIT_FOR_REFLEXIVE_INFO
        };
        out.push((
            actor,
            encode(&Message::new(
                p.version,
                Body::Start {
                    remote_server: host,
                    requests,
                },
            )),
        ));
    }

    /// The host's addresses to a client that sent its own.
    fn send_host_info(&mut self, client: i32, out: &mut Out) {
        let Some(info) = self
            .topology
            .host()
            .and_then(|h| self.peers.get(&h))
            .and_then(|h| h.reflexive.clone())
        else {
            return;
        };
        let Some(c) = self.peers.get_mut(&client) else {
            return;
        };
        c.wants_host_info = false;
        out.push((client, encode(&Message::new(c.version, info))));
    }

    /// Shared mode: a relayed Fusion packet from `actor` to the plugin. `players` is the
    /// room's player limit (0 = none), `master` its master client.
    pub fn relay(
        &mut self,
        actor: i32,
        data: &[u8],
        now: i64,
        players: usize,
        master: i32,
        log: &mut Vec<String>,
    ) -> Out {
        if !self.topology.is_shared() {
            return Out::new();
        }
        if self.topology.shared_server().is_none() {
            // Fusion 1 and 2 lay out the simulation layer differently: the version the
            // first Shared peer (the one whose config the session runs on) gave decides.
            let version = self
                .peers
                .values()
                .find(|p| p.server)
                .or_else(|| self.peers.get(&actor))
                .map(|p| p.version);
            let fusion = version.map_or((0, 0, 0), |v| v.fusion);
            let c = config_numbers(self.config.as_deref());
            let players = if players > 0 { players } else { c.players };
            let (a, b, d) = fusion;
            if fusion.0 >= 2 {
                let rates = c.resolve_rates();
                let v21 = fusion >= (2, 1, 0);
                log.push(format!(
                    "photon: Fusion Shared server up ({} ticks/s, {players} players; Fusion {a}.{b}.{d}, the Fusion {} layout; tick rates client {} / send {}, server {} / send {})",
                    rates[2],
                    if v21 { "2.1" } else { "2" },
                    rates[0],
                    rates[1],
                    rates[2],
                    rates[3]
                ));
                if fusion >= (2, 2, 0) || (!v21 && self.plugin_name() != PLUGIN_NAME) {
                    log.push(format!(
                        "gap: photon Fusion {a}.{b}.{d} Shared mode (plugin '{}') isn't a layout PeerParty knows (2.0.x, 2.1.x); it gets the nearest, and full relayed packets go to the fusion2-*.bin capture for diagnosis",
                        self.plugin_name()
                    ));
                }
                let mut server = if v21 {
                    SharedServer::V21(super::shared::v21::Server::new(rates, players))
                } else {
                    SharedServer::Classic(super::shared::Server::new_v2(rates, players))
                };
                for (a, p) in self
                    .peers
                    .iter()
                    .filter_map(|(a, p)| p.player.map(|i| (*a, i)))
                {
                    server.reserve(a, p);
                }
                self.topology = RoomTopology::Shared {
                    server: Some(Box::new(server)),
                };
                self.capture = Capture::open(now, log);
            } else {
                log.push(format!(
                    "photon: Fusion Shared server up ({} ticks/s, {players} players; Fusion {a}.{b}.{d}, the Fusion 1 layout)",
                    c.tick_rate
                ));
                let mut server =
                    SharedServer::Classic(super::shared::Server::new(c.tick_rate, players));
                for (a, p) in self
                    .peers
                    .iter()
                    .filter_map(|(a, p)| p.player.map(|i| (*a, i)))
                {
                    server.reserve(a, p);
                }
                self.topology = RoomTopology::Shared {
                    server: Some(Box::new(server)),
                };
            }
        }
        let Some(s) = self.topology.shared_server_mut() else {
            return Vec::new();
        };
        let out = s.packet(actor, data, now, master);
        log.append(s.log());
        if let Some(c) = self.capture.as_mut() {
            let kept = c.record(now, actor, 0, data) && c.records(now, &out, log);
            if !kept {
                self.capture = None;
            }
        }
        out
    }

    /// Shared mode timers: the server tick.
    pub fn tick(&mut self, now: i64, log: &mut Vec<String>) -> Out {
        let Some(s) = self.topology.shared_server_mut() else {
            return Out::new();
        };
        let out = s.tick(now);
        log.append(s.log());
        if let Some(c) = self.capture.as_mut()
            && !c.records(now, &out, log)
        {
            self.capture = None;
        }
        out
    }

    pub fn next_tick(&self, now: i64) -> Option<i64> {
        self.topology
            .shared_server()
            .filter(|s| s.players() > 0)
            .map(|s| s.next_tick(now))
    }

    /// An actor left the room. Returns any protocol event 100 messages to deliver
    /// (for example, `HostMigration` + `Snapshot` when the host drops with a stored snapshot).
    pub fn left(&mut self, actor: i32, log: &mut Vec<String>) -> Out {
        if let Some(s) = self.topology.shared_server_mut() {
            s.left(actor);
        }
        self.peers.remove(&actor);
        if self.topology.host() == Some(actor) {
            self.config = None;
            let mut remaining: Vec<i32> = self
                .peers
                .iter()
                .filter(|(_, p)| !p.server)
                .map(|(a, _)| *a)
                .collect();
            remaining.sort_unstable();
            if let Some(snap) = self.snapshot.take()
                && !remaining.is_empty()
            {
                let new_host = remaining[0];
                self.topology = RoomTopology::Migrating { new_host };
                for p in self.peers.values_mut() {
                    p.started = false;
                    p.reflexive = None;
                    p.wants_host_info = false;
                    p.awaiting_rejoin = true;
                }
                let mut out = Out::new();
                let other_clients = remaining.len() - 1;
                let snap_tick = snap.tick;
                if let Some(v) = self.peers.get(&new_host).map(|p| p.version) {
                    out.push((
                        new_host,
                        encode(&Message::new(
                            v,
                            Body::HostMigration {
                                peer_mode: PEER_SERVER,
                            },
                        )),
                    ));
                    out.push((
                        new_host,
                        encode(&Message::new(
                            v,
                            Body::Snapshot {
                                tick: snap.tick,
                                network_id: snap.network_id,
                                kind: snapshot_kind::DATA,
                                size: snap.size,
                                crc: snap.crc,
                                data: Some(snap.data),
                            },
                        )),
                    ));
                }
                for &client in &remaining[1..] {
                    if let Some(v) = self.peers.get(&client).map(|p| p.version) {
                        out.push((
                            client,
                            encode(&Message::new(
                                v,
                                Body::HostMigration {
                                    peer_mode: PEER_CLIENT,
                                },
                            )),
                        ));
                    }
                }
                log.push(format!(
                    "photon: Fusion host (actor {actor}) left; migrating to actor {new_host} with snapshot at tick {snap_tick} ({other_clients} other client(s))"
                ));
                return out;
            }
            self.snapshot = None;
            self.topology = RoomTopology::HostLeft(actor);
        } else if matches!(self.topology, RoomTopology::Migrating { new_host } if new_host == actor)
        {
            self.topology = RoomTopology::HostLeft(actor);
        }
        Out::new()
    }
}

/// What the Shared server takes from a session's NetworkProjectConfig.
#[derive(Debug, PartialEq)]
struct ConfigNumbers {
    tick_rate: u32,
    players: usize,
    /// Fusion 2.0's TickRateSelection indexes (0 = the client rate).
    server_index: u32,
    client_send_index: u32,
    server_send_index: u32,
    /// Fusion 2.1's explicit tick divisors (`Client / interval`), when present.
    server_tick_interval: Option<u32>,
    client_send_interval: Option<u32>,
    server_send_interval: Option<u32>,
}

impl ConfigNumbers {
    /// Resolved `[client, client_send, server, server_send]` rates: prefers Fusion 2.1's
    /// explicit `*Interval` divisors when present, falling back to Fusion 2.0's shift indexes.
    fn resolve_rates(&self) -> [u32; 4] {
        let fallback = super::shared::resolve_rates(
            self.tick_rate,
            self.server_index,
            self.client_send_index,
            self.server_send_index,
        );
        let div = |interval: Option<u32>, default: u32| {
            interval
                .filter(|&d| d > 0)
                .map_or(default, |d| (self.tick_rate / d).max(1))
        };
        [
            fallback[0],
            div(self.client_send_interval, fallback[1]),
            div(self.server_tick_interval, fallback[2]),
            div(self.server_send_interval, fallback[3]),
        ]
    }
}

/// The tick rate and player count from a serialized NetworkProjectConfig (its
/// Simulation section), or Fusion's defaults (60, 10). Fusion 1 says `TickRate` and
/// `DefaultPlayers`; Fusion 2 `TickRateSelection: {Client, ServerIndex, ...}` (and in
/// Fusion 2.1, `ServerTickInterval`, `ClientSendInterval`, `ServerSendInterval`) and
/// `PlayerCount`.
fn config_numbers(config: Option<&str>) -> ConfigNumbers {
    let number = |within: &str, key: &str| -> Option<f64> {
        let at = within.find(&format!("\"{key}\""))? + key.len() + 2;
        let rest = within[at..].trim_start().strip_prefix(':')?.trim_start();
        let end = rest
            .find(|ch: char| !(ch.is_ascii_digit() || ch == '.' || ch == '-'))
            .unwrap_or(rest.len());
        rest[..end].parse().ok()
    };
    let c = config.unwrap_or("");
    let selection = c.find("\"TickRateSelection\"").map(|at| {
        let s = &c[at..];
        &s[..s.find('}').unwrap_or(s.len())]
    });
    let index = |key: &str| {
        selection
            .and_then(|s| number(s, key))
            .filter(|i| (0.0..8.0).contains(i))
            .map_or(0, |i| i as u32)
    };
    let interval = |key: &str| {
        selection
            .and_then(|s| number(s, key))
            .filter(|i| (1.0..=256.0).contains(i))
            .map(|i| i as u32)
    };
    let tick_rate = selection
        .and_then(|s| number(s, "Client"))
        .or_else(|| number(c, "TickRate"))
        .filter(|t| *t >= 1.0)
        .map_or(60, |t| (t as u32).min(1000));
    let players = number(c, "PlayerCount")
        .or_else(|| number(c, "DefaultPlayers"))
        .filter(|p| *p >= 1.0)
        .map_or(10, |p| p as usize);
    ConfigNumbers {
        tick_rate,
        players,
        server_index: index("ServerIndex"),
        client_send_index: index("ClientSendIndex"),
        server_send_index: index("ServerSendIndex"),
        server_tick_interval: interval("ServerTickInterval"),
        client_send_interval: interval("ClientSendInterval"),
        server_send_interval: interval("ServerSendInterval"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const V: Version = Version {
        protocol: 6,
        fusion: (2, 0, 6),
    };

    fn join(peer_mode: u8, game_mode: u8) -> Vec<u8> {
        encode(&Message::new(
            V,
            Body::Join {
                kind: 1,
                game_mode,
                peer_mode,
                requests: 0,
                unique_id: None,
                player_ref: -1,
                player_counter: 0,
            },
        ))
    }

    fn reflexive(actor: i32, private: u64) -> Vec<u8> {
        encode(&Message::new(
            V,
            Body::ReflexiveInfo {
                actor,
                public: [0; 3],
                private: [private, 0, 0],
                nat: 2,
                unique_id: None,
            },
        ))
    }

    fn bodies(out: &Out, to: i32) -> Vec<Body> {
        out.iter()
            .filter(|(a, _)| *a == to)
            .flat_map(|(_, d)| decode(d))
            .map(|m| m.body)
            .collect()
    }

    /// A Fusion 2 client takes its PlayerRef from the Join that confirms it: without it
    /// (a protocol 6 answer) every client was player 0, and a second one took the first's
    /// objects for its own and never got its own player going.
    #[test]
    fn shared_peers_get_their_player_in_the_join_and_the_connection() {
        let v10 = Version {
            protocol: 10,
            fusion: (2, 0, 9),
        };
        let join = |kind| {
            encode(&Message::new(
                v10,
                Body::Join {
                    kind,
                    game_mode: SHARED,
                    peer_mode: PEER_CLIENT,
                    requests: 0,
                    unique_id: None,
                    player_ref: -1,
                    player_counter: 0,
                },
            ))
        };
        let mut p = Plugin::default();
        let mut log = Vec::new();
        let mut players = Vec::new();
        for actor in [1, 2] {
            let out = p.handle(actor, &join(1), || [actor as u8; 8], &mut log);
            let m: Vec<Message> = out
                .iter()
                .filter(|(a, _)| *a == actor)
                .flat_map(|(_, d)| decode(d))
                .collect();
            assert_eq!(m[0].version.protocol, 10, "answered in its own protocol");
            let Body::Join {
                kind: 2,
                player_ref,
                ..
            } = m[0].body
            else {
                panic!("{:?}", m[0])
            };
            players.push(player_ref);
        }
        assert_eq!(players, vec![0, 1]);
        // Their connections to the Shared server: actor 2 first, still player 1.
        for actor in [2, 1] {
            let mut c = vec![0u8; 152];
            c[0] = 1;
            c[1] = 1;
            let out = p.relay(actor, &c, 10, 4, 1, &mut log);
            let (_, a) = out.iter().find(|(to, _)| *to == actor).unwrap();
            assert_eq!(
                i16::from_le_bytes([a[10], a[11]]),
                actor as i16 - 1,
                "actor {actor}"
            );
        }
        // A Join at protocol 10 reads back whole.
        let m = Message::new(
            v10,
            Body::Join {
                kind: 2,
                game_mode: SHARED,
                peer_mode: PEER_CLIENT,
                requests: 2,
                unique_id: Some(vec![9; 8]),
                player_ref: 5,
                player_counter: 0,
            },
        );
        assert_eq!(decode(&encode(&m)), vec![m]);
    }

    #[test]
    fn bit_stream_matches_fusions_layout() {
        // A bool then a byte straddles a byte boundary, low bit first.
        let mut w = BitWriter::default();
        w.bool(true);
        w.u8(0xFF);
        w.string(Some("ab"));
        assert_eq!(w.data[0], 0xFF);
        assert_eq!(w.data[1] & 1, 1);
        let mut r = BitReader::new(&w.data);
        assert_eq!(r.bool(), Some(true));
        assert_eq!(r.u8(), Some(0xFF));
        assert_eq!(r.string(), Some(Some("ab".into())));
        for m in [
            Message::new(
                V,
                Body::Join {
                    kind: 2,
                    game_mode: 1,
                    peer_mode: 2,
                    requests: 6,
                    unique_id: Some(vec![1, 2, 3, 4, 5, 6, 7, 8]),
                    player_ref: -1,
                    player_counter: 0,
                },
            ),
            Message::new(
                V,
                Body::Start {
                    remote_server: 3,
                    requests: 4,
                },
            ),
            Message::new(
                V,
                Body::Snapshot {
                    tick: 99,
                    network_id: 7,
                    kind: 2,
                    size: 0,
                    crc: 0,
                    data: None,
                },
            ),
            Message::new(
                V,
                Body::NetworkConfig {
                    kind: 2,
                    config: Some("{\"x\":1}".into()),
                },
            ),
            Message::new(
                Version {
                    protocol: 1,
                    fusion: (0, 0, 0),
                },
                Body::Disconnect { reason: 5 },
            ),
        ] {
            assert_eq!(
                decode(&encode(&m)),
                vec![if m.version.protocol < 3 {
                    Message {
                        custom: Some(String::new()),
                        ..m.clone()
                    }
                } else {
                    m.clone()
                }]
            );
        }
    }

    #[test]
    fn host_and_client_are_introduced() {
        let mut p = Plugin::default();
        let mut log = Vec::new();
        let uid = || [9u8; 8];
        // The client comes first and waits for the host.
        let out = p.handle(2, &join(PEER_CLIENT, CLIENT_SERVER), uid, &mut log);
        assert!(matches!(bodies(&out, 2)[..], [Body::Join { kind: 2, .. }]));
        let out = p.handle(1, &join(PEER_SERVER, CLIENT_SERVER), uid, &mut log);
        let host = bodies(&out, 1);
        assert!(
            matches!(host[0], Body::Join { kind: 2, requests, .. } if requests & join_requests::NETWORK_CONFIG != 0)
        );
        assert!(matches!(
            host[1],
            Body::Start {
                remote_server: 1,
                ..
            }
        ));
        assert!(matches!(
            bodies(&out, 2)[..],
            [Body::Start {
                remote_server: 1,
                requests: start_requests::WAIT_FOR_REFLEXIVE_INFO
            }]
        ));
        // Addresses: the client's reaches the host; the host's reaches the client once known.
        let out = p.handle(2, &reflexive(2, 0xC0A8), uid, &mut log);
        assert!(
            matches!(bodies(&out, 1)[..], [Body::ReflexiveInfo { actor: 2, ref unique_id, .. }] if unique_id.as_deref() == Some(&[9u8; 8][..]))
        );
        assert!(bodies(&out, 2).is_empty());
        let out = p.handle(1, &reflexive(1, 0xC0A9), uid, &mut log);
        assert!(matches!(
            bodies(&out, 2)[..],
            [Body::ReflexiveInfo {
                actor: 1,
                private: [0xC0A9, 0, 0],
                ..
            }]
        ));
        // Host-migration snapshots are confirmed.
        let snap = encode(&Message::new(
            V,
            Body::Snapshot {
                tick: 50,
                network_id: 3,
                kind: 1,
                size: 64,
                crc: 1,
                data: Some(vec![1; 10]),
            },
        ));
        let out = p.handle(1, &snap, uid, &mut log);
        assert!(matches!(
            bodies(&out, 1)[..],
            [Body::Snapshot {
                tick: 50,
                kind: 2,
                ..
            }]
        ));
    }

    #[test]
    fn early_client_reflexive_info_reaches_host_on_join() {
        let mut p = Plugin::default();
        let mut log = Vec::new();
        let uid = || [9u8; 8];
        p.handle(2, &join(PEER_CLIENT, CLIENT_SERVER), uid, &mut log);
        // Client reports its reflexive addresses before the host has joined.
        let out = p.handle(2, &reflexive(2, 0xC0A8), uid, &mut log);
        assert!(out.is_empty());
        // When the host joins, it receives the client's cached ReflexiveInfo.
        let out = p.handle(1, &join(PEER_SERVER, CLIENT_SERVER), uid, &mut log);
        assert!(bodies(&out, 1).iter().any(|b| matches!(
            b,
            Body::ReflexiveInfo { actor: 2, private: [0xC0A8, 0, 0], unique_id, .. }
                if unique_id.as_deref() == Some(&[9u8; 8][..])
        )));
    }

    #[test]
    fn shared_peers_connect_to_the_plugin() {
        let mut p = Plugin::default();
        let mut log = Vec::new();
        let out = p.handle(1, &join(PEER_CLIENT, SHARED), || [1; 8], &mut log);
        assert!(matches!(
            bodies(&out, 1)[..],
            [
                Body::Join {
                    kind: 2,
                    requests: join_requests::NETWORK_CONFIG,
                    ..
                },
                Body::Start {
                    requests: start_requests::CONNECT_TO_SHARED,
                    ..
                }
            ]
        ));
        // A duplicate Join from the first peer before its NetworkConfig arrives keeps
        // its server flag and config request.
        let out = p.handle(1, &join(PEER_CLIENT, SHARED), || [1; 8], &mut log);
        assert!(matches!(
            bodies(&out, 1)[..],
            [
                Body::Join {
                    kind: 2,
                    requests: join_requests::NETWORK_CONFIG,
                    ..
                },
                Body::Start {
                    requests: start_requests::CONNECT_TO_SHARED,
                    ..
                }
            ]
        ));
        let out = p.handle(2, &join(PEER_CLIENT, SHARED), || [2; 8], &mut log);
        assert!(matches!(
            bodies(&out, 2)[..],
            [
                Body::Join {
                    kind: 2,
                    requests: 0,
                    ..
                },
                Body::Start { .. }
            ]
        ));
        let config = r#"{"Simulation":{"InputDataWordCount":0,"TickRate":30,"DefaultPlayers":4}}"#;
        p.handle(
            1,
            &encode(&Message::new(
                V,
                Body::NetworkConfig {
                    kind: 2,
                    config: Some(config.into()),
                },
            )),
            || [1; 8],
            &mut log,
        );
        let c = config_numbers(p.config.as_deref());
        assert_eq!((c.tick_rate, c.players), (30, 4));
        // A duplicate Join after NetworkConfig keeps the server flag without re-requesting config.
        let out = p.handle(1, &join(PEER_CLIENT, SHARED), || [1; 8], &mut log);
        assert!(matches!(
            bodies(&out, 1)[..],
            [
                Body::Join {
                    kind: 2,
                    requests: 0,
                    ..
                },
                Body::Start {
                    requests: start_requests::CONNECT_TO_SHARED,
                    ..
                }
            ]
        ));
        assert!(p.peers[&1].server);
        // Fusion 2's names; the selection's "Client" is read inside it, not elsewhere.
        let f2 = r#"{"PeerMode":0,"Client":5,"Simulation":{"PlayerCount":6,"TickRateSelection":{"Client":64,"ServerIndex":1,"ClientSendIndex":0,"ServerSendIndex":2}}}"#;
        let c = config_numbers(Some(f2));
        assert_eq!(
            (
                c.tick_rate,
                c.players,
                c.server_index,
                c.client_send_index,
                c.server_send_index
            ),
            (64, 6, 1, 0, 2)
        );
        assert_eq!(c.resolve_rates(), [64, 64, 32, 16]);
        // Fusion 2.1 carries explicit *Interval divisors alongside the legacy *Index fields.
        let f21 = r#"{"Simulation":{"PlayerCount":4,"TickRateSelection":{"Client":32,"ClientSendInterval":2,"ServerTickInterval":1,"ServerSendInterval":2,"ClientSendIndex":2,"ServerIndex":1,"ServerSendIndex":2}}}"#;
        assert_eq!(config_numbers(Some(f21)).resolve_rates(), [32, 16, 32, 16]);
        // A Host mode peer can't join a Shared room.
        let out = p.handle(3, &join(PEER_SERVER, CLIENT_SERVER), || [3; 8], &mut log);
        assert!(matches!(
            bodies(&out, 3)[..],
            [Body::Disconnect {
                reason: INCOMPATIBLE_CONFIGURATION
            }]
        ));
    }

    #[test]
    fn second_hosts_are_refused() {
        let mut p = Plugin::default();
        let mut log = Vec::new();
        p.handle(1, &join(PEER_SERVER, CLIENT_SERVER), || [1; 8], &mut log);
        let out = p.handle(2, &join(PEER_SERVER, CLIENT_SERVER), || [2; 8], &mut log);
        assert!(matches!(
            bodies(&out, 2)[..],
            [Body::Disconnect {
                reason: SERVER_ALREADY_IN_ROOM
            }]
        ));
        // The host leaves: the session ended with it, nobody else takes it over; the
        // same actor rejoining does.
        assert!(p.left(1, &mut log).is_empty());
        let out = p.handle(3, &join(PEER_SERVER, CLIENT_SERVER), || [3; 8], &mut log);
        assert!(matches!(
            bodies(&out, 3)[..],
            [Body::Disconnect {
                reason: SERVER_ALREADY_IN_ROOM
            }]
        ));
        let out = p.handle(1, &join(PEER_SERVER, CLIENT_SERVER), || [1; 8], &mut log);
        assert!(
            !bodies(&out, 1)
                .iter()
                .any(|b| matches!(b, Body::Disconnect { .. })),
            "the host's own rejoin"
        );
    }

    #[test]
    fn versioned_plugin_names_and_protocol_gaps_are_logged() {
        assert!(is_plugin_name("FusionPlugin"));
        assert!(is_plugin_name("FusionPlugin21"));
        assert!(!is_plugin_name("FusionPluginBeta"));
        assert!(!is_plugin_name("OtherPlugin"));

        let mut p = Plugin::with_name("FusionPlugin21".into());
        let mut log = Vec::new();
        let v12 = Version {
            protocol: 12,
            fusion: (2, 1, 1),
        };
        let join = Body::Join {
            kind: 1,
            game_mode: SHARED,
            peer_mode: PEER_CLIENT,
            requests: 0,
            unique_id: None,
            player_ref: -1,
            player_counter: 0,
        };
        // Fusion 2.1's own protocol (12) is spoken: no gap.
        let out = p.handle(
            1,
            &encode(&Message::new(v12, join.clone())),
            || [1; 8],
            &mut log,
        );
        assert!(!out.is_empty());
        assert!(!log.iter().any(|l| l.contains("gap:")), "{log:?}");
        // A newer one is read as 12 and said.
        let mut raw = encode(&Message::new(v12, join));
        raw[1] = 13;
        let out = p.handle(2, &raw, || [2; 8], &mut log);
        assert!(!out.is_empty());
        assert!(
            log.iter().any(|l| l.contains("gap:")
                && l.contains("protocol 13")
                && l.contains("FusionPlugin21")),
            "{log:?}"
        );

        log.clear();
        p.handle(1, &[99, 11, 2, 0, 0, 0], || [1; 8], &mut log);
        assert!(
            log.iter().any(|l| l.contains("gap:")
                && l.contains("stopped at bit 0")
                && l.contains("id=Some(99)")),
            "{log:?}"
        );
    }

    const V21: Version = Version {
        protocol: 12,
        fusion: (2, 1, 1),
    };

    fn join21(peer_mode: u8, game_mode: u8) -> Vec<u8> {
        encode(&Message::new(
            V21,
            Body::Join {
                kind: 1,
                game_mode,
                peer_mode,
                requests: 0,
                unique_id: None,
                player_ref: 0,
                player_counter: 0,
            },
        ))
    }

    /// Fusion 2.1 (protocol 12, V1_7_0) adds the player counter after Join's encryption
    /// keys and three messages; a client that read them as protocol 10 lost every field
    /// after the keys (and the custom data string).
    #[test]
    fn fusion_2_1_messages_read_back_whole() {
        let join = Body::Join {
            kind: 2,
            game_mode: SHARED,
            peer_mode: PEER_CLIENT,
            requests: 2,
            unique_id: Some(vec![7; 8]),
            player_ref: 3,
            player_counter: 4,
        };
        let m = Message::new(V21, join.clone());
        assert_eq!(decode(&encode(&m)), vec![m.clone()]);
        // The counter is 32 bits, only from protocol 12 on.
        let v11 = Message::new(
            Version {
                protocol: 11,
                ..V21
            },
            join,
        );
        assert_eq!(encode(&m).len(), encode(&v11).len() + 4);
        let Body::Join { player_counter, .. } = decode(&encode(&v11))[0].body else {
            unreachable!()
        };
        assert_eq!(player_counter, 0);
        for body in [
            Body::PlayerRefMapping {
                actor: 5,
                player_ref: 2,
                unique_id: Some(vec![1, 2, 3, 4, 5, 6, 7, 8]),
            },
            Body::ChangeMasterClient { candidate: 3 },
            Body::DummyTrafficSync {
                interval: 1000,
                size: 16,
            },
        ] {
            let m = Message::new(V21, body);
            assert_eq!(decode(&encode(&m)), vec![m]);
        }
        // Several in one event, as Fusion packs them.
        let mut w = BitWriter::default();
        Message::new(V21, Body::ChangeMasterClient { candidate: 2 }).write(&mut w);
        Message::new(
            V21,
            Body::Start {
                remote_server: 0,
                requests: start_requests::CONNECT_TO_SHARED,
            },
        )
        .write(&mut w);
        assert_eq!(decode(&w.data).len(), 2);
    }

    /// Fusion 2.1 takes every peer's PlayerRef from its Join confirmation (Host mode
    /// too), and its host throws "No PlayerRef mapping was found" for a client
    /// connection the plugin didn't map; the plugin's players start at 1.
    #[test]
    fn fusion_2_1_host_mode_peers_get_players_and_the_host_their_mappings() {
        let mut p = Plugin::with_name("FusionPlugin21".into());
        let mut log = Vec::new();
        // A client before the host.
        let out = p.handle(3, &join21(PEER_CLIENT, CLIENT_SERVER), || [3; 8], &mut log);
        let m: Vec<Message> = out
            .iter()
            .filter(|(a, _)| *a == 3)
            .flat_map(|(_, d)| decode(d))
            .collect();
        assert_eq!(m[0].version.protocol, 12, "answered in its own protocol");
        assert!(
            matches!(
                m[0].body,
                Body::Join {
                    kind: 2,
                    player_ref: 1,
                    player_counter: 1,
                    ..
                }
            ),
            "{:?}",
            m[0]
        );
        let out = p.handle(1, &join21(PEER_SERVER, CLIENT_SERVER), || [1; 8], &mut log);
        let host = bodies(&out, 1);
        assert!(
            matches!(
                host[0],
                Body::Join {
                    kind: 2,
                    player_ref: 2,
                    player_counter: 2,
                    ..
                }
            ),
            "{host:?}"
        );
        assert!(
            host.iter().any(|b| matches!(b, Body::PlayerRefMapping { actor: 3, player_ref: 1, unique_id } if unique_id.as_deref() == Some(&[3u8; 8][..]))),
            "{host:?}"
        );
        assert!(host.iter().any(|b| matches!(
            b,
            Body::Start {
                remote_server: 1,
                ..
            }
        )));
        // A client after the host: its mapping goes to the host at once.
        let out = p.handle(4, &join21(PEER_CLIENT, CLIENT_SERVER), || [4; 8], &mut log);
        assert!(matches!(
            bodies(&out, 4)[0],
            Body::Join {
                kind: 2,
                player_ref: 3,
                player_counter: 3,
                ..
            }
        ));
        assert!(matches!(
            bodies(&out, 1)[..],
            [Body::PlayerRefMapping {
                actor: 4,
                player_ref: 3,
                ..
            }]
        ));
        // Fusion 2.0 protocol 6 Host mode is answered as before (protocol 6, no players).
        let mut old = Plugin::default();
        let out = old.handle(1, &join(PEER_SERVER, CLIENT_SERVER), || [1; 8], &mut log);
        let m: Vec<Message> = out.iter().flat_map(|(_, d)| decode(d)).collect();
        assert_eq!(m[0].version.protocol, 6);
        assert!(matches!(m[0].body, Body::Join { player_ref: -1, .. }));
        // Fusion 2.0 protocol 10 Host mode also gets players (starting at 0) and mappings.
        let v10 = Version {
            protocol: 10,
            fusion: (2, 0, 11),
        };
        let join10 = |peer_mode| {
            encode(&Message::new(
                v10,
                Body::Join {
                    kind: 1,
                    game_mode: CLIENT_SERVER,
                    peer_mode,
                    requests: 0,
                    unique_id: None,
                    player_ref: 0,
                    player_counter: 0,
                },
            ))
        };
        let mut p10 = Plugin::default();
        let out = p10.handle(1, &join10(PEER_SERVER), || [1; 8], &mut log);
        let m: Vec<Message> = out
            .iter()
            .filter(|(a, _)| *a == 1)
            .flat_map(|(_, d)| decode(d))
            .collect();
        assert_eq!(m[0].version.protocol, 10);
        assert!(
            matches!(
                m[0].body,
                Body::Join {
                    kind: 2,
                    player_ref: 0,
                    ..
                }
            ),
            "{:?}",
            m[0]
        );
        let out = p10.handle(2, &join10(PEER_CLIENT), || [2; 8], &mut log);
        assert!(matches!(
            bodies(&out, 2)[0],
            Body::Join {
                kind: 2,
                player_ref: 1,
                ..
            }
        ));
        assert!(matches!(
            bodies(&out, 1)[..],
            [Body::PlayerRefMapping {
                actor: 2,
                player_ref: 1,
                ..
            }]
        ));
    }

    #[test]
    fn fusion_2_1_shared_players_start_at_1_and_master_client_requests_go_to_the_room() {
        let mut p = Plugin::with_name("FusionPlugin21".into());
        let mut log = Vec::new();
        let mut players = Vec::new();
        for actor in [1, 2] {
            let out = p.handle(
                actor,
                &join21(PEER_CLIENT, SHARED),
                || [actor as u8; 8],
                &mut log,
            );
            let Body::Join {
                kind: 2,
                player_ref,
                player_counter,
                ..
            } = bodies(&out, actor)[0]
            else {
                panic!()
            };
            players.push((player_ref, player_counter));
        }
        assert_eq!(players, vec![(1, 1), (2, 2)]);
        assert_eq!(p.take_master_request(), None);
        let out = p.handle(
            1,
            &encode(&Message::new(
                V21,
                Body::ChangeMasterClient { candidate: 2 },
            )),
            || [1; 8],
            &mut log,
        );
        assert!(out.is_empty());
        assert_eq!(p.take_master_request(), Some(2));
        assert_eq!(p.take_master_request(), None);
        assert!(!log.iter().any(|l| l.contains("unhandled")), "{log:?}");
    }

    /// Fusion 2.1 Shared sessions get the 2.1 server (V2 transport): the 2.0 one answered
    /// a 2.1 client's packets with nothing it could read.
    #[test]
    fn fusion_2_1_shared_sessions_get_the_2_1_server() {
        let mut p = Plugin::with_name("FusionPlugin21".into());
        let mut log = Vec::new();
        p.handle(1, &join21(PEER_CLIENT, SHARED), || [1; 8], &mut log);
        let mut c = vec![0u8; 152];
        c[0] = 1;
        c[1] = 1;
        let out = p.relay(1, &c, 10, 4, 1, &mut log);
        let (_, a) = out.iter().find(|(to, _)| *to == 1).unwrap();
        assert_eq!(
            (a[0], a[1], i16::from_le_bytes([a[10], a[11]])),
            (1, 2, 1),
            "Accepted, with the player from the Join"
        );
        let out = p.tick(100, &mut log);
        let (_, s) = out.iter().find(|(to, _)| *to == 1).expect("a state packet");
        assert_eq!((s[0], s[2]), (250, 1), "a V2 packet on the Game channel");
        assert!(
            log.iter().any(|l| l.contains("the Fusion 2.1 layout")),
            "{log:?}"
        );
        assert!(!log.iter().any(|l| l.contains("gap:")), "{log:?}");
        // Fusion 2.0 keeps the 2.0 server.
        let mut old = Plugin::default();
        old.handle(1, &join(PEER_CLIENT, SHARED), || [1; 8], &mut log);
        old.relay(1, &c, 10, 4, 1, &mut log);
        let out = old.tick(100, &mut log);
        assert!(out.iter().all(|(_, s)| s[0] != 250));
    }

    #[test]
    fn fusion_protocol_and_hygiene_fixes() {
        let mut log = Vec::new();
        // 1. Pre-protocol-8 host must not receive PlayerRefMapping when a protocol-12 client joins.
        let mut mixed = Plugin::default();
        let _ = mixed.handle(1, &join(PEER_SERVER, CLIENT_SERVER), || [1; 8], &mut log);
        let out = mixed.handle(2, &join21(PEER_CLIENT, CLIENT_SERVER), || [2; 8], &mut log);
        assert!(
            !bodies(&out, 1)
                .iter()
                .any(|b| matches!(b, Body::PlayerRefMapping { .. })),
            "protocol 6 host must not receive PlayerRefMapping"
        );

        // 2. player_counter is monotonically non-decreasing across peer leaves.
        let mut p = Plugin::with_name("FusionPlugin21".into());
        let _ = p.handle(1, &join21(PEER_CLIENT, SHARED), || [1; 8], &mut log);
        let _ = p.handle(2, &join21(PEER_CLIENT, SHARED), || [2; 8], &mut log);
        p.left(2, &mut log);
        let out = p.handle(3, &join21(PEER_CLIENT, SHARED), || [3; 8], &mut log);
        assert!(matches!(
            bodies(&out, 3)[0],
            Body::Join {
                kind: 2,
                player_ref: 2,
                player_counter: 2,
                ..
            }
        ));
        p.left(2, &mut log);
        p.left(3, &mut log);
        let out = p.handle(4, &join21(PEER_CLIENT, SHARED), || [4; 8], &mut log);
        assert!(matches!(
            bodies(&out, 4)[0],
            Body::Join {
                kind: 2,
                player_counter: 2,
                ..
            }
        ));

        // 3. Disconnect and Snapshot ACK preserve the peer's negotiated protocol version.
        let mut hp = Plugin::with_name("FusionPlugin21".into());
        let _ = hp.handle(1, &join21(PEER_SERVER, CLIENT_SERVER), || [1; 8], &mut log);
        let snap = encode(&Message::new(
            V21,
            Body::Snapshot {
                tick: 10,
                network_id: 1,
                kind: 1,
                size: 0,
                crc: 0,
                data: None,
            },
        ));
        let out = hp.handle(1, &snap, || [1; 8], &mut log);
        let ack_msgs: Vec<Message> = out
            .iter()
            .filter(|(a, _)| *a == 1)
            .flat_map(|(_, d)| decode(d))
            .collect();
        assert_eq!(ack_msgs.len(), 1);
        assert_eq!(ack_msgs[0].version.protocol, 12);
        let disc_out = hp.handle(2, &join21(PEER_SERVER, CLIENT_SERVER), || [2; 8], &mut log);
        let disc_msgs: Vec<Message> = disc_out
            .iter()
            .filter(|(a, _)| *a == 2)
            .flat_map(|(_, d)| decode(d))
            .collect();
        assert_eq!(disc_msgs.len(), 1);
        assert_eq!(disc_msgs[0].version.protocol, 12);
        assert!(matches!(disc_msgs[0].body, Body::Disconnect { .. }));

        // 4. Capture::open stays disabled when photon_trace is false (default).
        assert!(Capture::open(0, &mut log).is_none());
    }

    fn snapshot_msg(
        v: Version,
        tick: i32,
        network_id: u32,
        kind: u8,
        size: i32,
        crc: u64,
        data: Option<Vec<u8>>,
    ) -> Vec<u8> {
        encode(&Message::new(
            v,
            Body::Snapshot {
                tick,
                network_id,
                kind,
                size,
                crc,
                data,
            },
        ))
    }

    #[test]
    fn host_migration_full_sequence_and_promotion() {
        let mut p = Plugin::with_name("FusionPlugin21".into());
        let mut log = Vec::new();
        // Host (actor 1) + two clients (actors 2 and 3) join in Fusion 2.1 protocol 12.
        p.handle(1, &join21(PEER_SERVER, CLIENT_SERVER), || [1; 8], &mut log);
        p.handle(2, &join21(PEER_CLIENT, CLIENT_SERVER), || [2; 8], &mut log);
        p.handle(3, &join21(PEER_CLIENT, CLIENT_SERVER), || [3; 8], &mut log);

        // Host uploads a snapshot -> confirmed with kind=2.
        let payload = vec![0xAB; 64];
        let out = p.handle(
            1,
            &snapshot_msg(
                V21,
                120,
                42,
                snapshot_kind::DATA,
                0,
                0xDEAD_BEEF,
                Some(payload.clone()),
            ),
            || [1; 8],
            &mut log,
        );
        assert!(matches!(
            bodies(&out, 1)[..],
            [Body::Snapshot {
                tick: 120,
                network_id: 42,
                kind: snapshot_kind::CONFIRMATION,
                ..
            }]
        ));

        // Host drops -> actor 2 (lowest remaining) gets HostMigration(Server) + Snapshot(Data);
        // actor 3 gets HostMigration(Client) only.
        let mig = p.left(1, &mut log);
        let to_host: Vec<Message> = mig
            .iter()
            .filter(|(a, _)| *a == 2)
            .flat_map(|(_, d)| decode(d))
            .collect();
        assert_eq!(to_host.len(), 2);
        assert_eq!(to_host[0].version.protocol, 12);
        assert_eq!(
            to_host[0].body,
            Body::HostMigration {
                peer_mode: PEER_SERVER
            }
        );
        assert_eq!(
            to_host[1].body,
            Body::Snapshot {
                tick: 120,
                network_id: 42,
                kind: snapshot_kind::DATA,
                size: 0,
                crc: 0xDEAD_BEEF,
                data: Some(payload),
            }
        );
        assert_eq!(
            bodies(&mig, 3),
            vec![Body::HostMigration {
                peer_mode: PEER_CLIENT
            }]
        );

        // Non-elected actor 3 cannot hijack host role during migration.
        let out = p.handle(3, &join21(PEER_SERVER, CLIENT_SERVER), || [3; 8], &mut log);
        assert!(matches!(
            bodies(&out, 3)[..],
            [Body::Disconnect {
                reason: SERVER_ALREADY_IN_ROOM
            }]
        ));

        // Elected new host (actor 2) joins as Server -> promoted, gets Join + Start;
        // actor 3 has not sent its post-migration Join yet, so it must NOT get Start prematurely.
        let out = p.handle(2, &join21(PEER_SERVER, CLIENT_SERVER), || [22; 8], &mut log);
        let h_bodies = bodies(&out, 2);
        assert!(matches!(
            h_bodies[0],
            Body::Join {
                kind: 2,
                peer_mode: PEER_SERVER,
                requests,
                ..
            } if requests & join_requests::NETWORK_CONFIG != 0
        ));
        assert!(h_bodies.iter().any(|b| matches!(
            b,
            Body::Start {
                remote_server: 2,
                requests: 0
            }
        )));
        assert!(
            bodies(&out, 3).is_empty(),
            "client awaiting post-migration Join must not receive premature Start"
        );

        // Actor 3 sends its post-migration Join(Client) -> gets Join + Start pointing at actor 2,
        // and new host actor 2 gets PlayerRefMapping for actor 3.
        let out = p.handle(3, &join21(PEER_CLIENT, CLIENT_SERVER), || [33; 8], &mut log);
        assert!(matches!(
            bodies(&out, 3)[..],
            [
                Body::Join {
                    kind: 2,
                    peer_mode: PEER_CLIENT,
                    ..
                },
                Body::Start {
                    remote_server: 2,
                    requests: start_requests::WAIT_FOR_REFLEXIVE_INFO
                }
            ]
        ));
        assert!(matches!(
            bodies(&out, 2)[..],
            [Body::PlayerRefMapping { actor: 3, .. }]
        ));

        // Post-migration ReflexiveInfo exchange connects actor 3 to new host actor 2.
        let out = p.handle(3, &reflexive(3, 0x3333), || [33; 8], &mut log);
        assert!(matches!(
            bodies(&out, 2)[..],
            [Body::ReflexiveInfo {
                actor: 3,
                private: [0x3333, 0, 0],
                ..
            }]
        ));
        let out = p.handle(2, &reflexive(2, 0x2222), || [22; 8], &mut log);
        assert!(matches!(
            bodies(&out, 3)[..],
            [Body::ReflexiveInfo {
                actor: 2,
                private: [0x2222, 0, 0],
                ..
            }]
        ));
    }

    #[test]
    fn host_migration_client_rejoins_before_new_host() {
        let mut p = Plugin::default();
        let mut log = Vec::new();
        p.handle(1, &join(PEER_SERVER, CLIENT_SERVER), || [1; 8], &mut log);
        p.handle(2, &join(PEER_CLIENT, CLIENT_SERVER), || [2; 8], &mut log);
        p.handle(3, &join(PEER_CLIENT, CLIENT_SERVER), || [3; 8], &mut log);
        p.handle(
            1,
            &snapshot_msg(V, 10, 1, snapshot_kind::DATA, 16, 99, Some(vec![7; 16])),
            || [1; 8],
            &mut log,
        );
        let mig = p.left(1, &mut log);
        assert_eq!(bodies(&mig, 2).len(), 2);
        assert_eq!(bodies(&mig, 3).len(), 1);

        // Client 3 re-joins BEFORE elected host 2: gets Join confirmation only (waits for Start).
        let out = p.handle(3, &join(PEER_CLIENT, CLIENT_SERVER), || [33; 8], &mut log);
        assert!(matches!(bodies(&out, 3)[..], [Body::Join { kind: 2, .. }]));

        // Elected host 2 joins as Server: both host 2 and waiting client 3 now receive Start.
        let out = p.handle(2, &join(PEER_SERVER, CLIENT_SERVER), || [22; 8], &mut log);
        assert!(bodies(&out, 2).iter().any(|b| matches!(
            b,
            Body::Start {
                remote_server: 2,
                requests: 0
            }
        )));
        assert!(matches!(
            bodies(&out, 3)[..],
            [Body::Start {
                remote_server: 2,
                requests: start_requests::WAIT_FOR_REFLEXIVE_INFO
            }]
        ));
    }

    #[test]
    fn host_migration_edge_cases_and_snapshot_bounds() {
        let mut p = Plugin::default();
        let mut log = Vec::new();
        p.handle(1, &join(PEER_SERVER, CLIENT_SERVER), || [1; 8], &mut log);
        p.handle(2, &join(PEER_CLIENT, CLIENT_SERVER), || [2; 8], &mut log);

        // Non-host snapshot upload and clear are ignored (no confirmation, nothing stored).
        let out = p.handle(
            2,
            &snapshot_msg(V, 50, 5, snapshot_kind::DATA, 4, 1, Some(vec![9; 4])),
            || [2; 8],
            &mut log,
        );
        assert!(out.is_empty());
        assert!(p.snapshot.is_none());

        // Newer tick replaces older tick; stale older tick does NOT overwrite newer tick.
        p.handle(
            1,
            &snapshot_msg(V, 100, 10, snapshot_kind::DATA, 4, 111, Some(vec![1; 4])),
            || [1; 8],
            &mut log,
        );
        p.handle(
            1,
            &snapshot_msg(V, 80, 8, snapshot_kind::DATA, 4, 222, Some(vec![2; 4])),
            || [1; 8],
            &mut log,
        );
        assert_eq!(p.snapshot.as_ref().map(|s| s.tick), Some(100));
        p.handle(
            1,
            &snapshot_msg(V, 150, 15, snapshot_kind::DATA, 4, 333, Some(vec![3; 4])),
            || [1; 8],
            &mut log,
        );
        assert_eq!(
            p.snapshot.as_ref().map(|s| (s.tick, s.crc)),
            Some((150, 333))
        );

        // Non-host cannot clear host's snapshot.
        let out = p.handle(
            2,
            &snapshot_msg(V, 0, 0, snapshot_kind::CLEAR, 0, 0, None),
            || [2; 8],
            &mut log,
        );
        assert!(out.is_empty());
        assert!(p.snapshot.is_some());

        // Host Clear removes stored snapshot -> host leaving produces no migration.
        let out = p.handle(
            1,
            &snapshot_msg(V, 0, 0, snapshot_kind::CLEAR, 0, 0, None),
            || [1; 8],
            &mut log,
        );
        assert!(out.is_empty());
        assert!(p.snapshot.is_none());
        let mig = p.left(1, &mut log);
        assert!(mig.is_empty());

        // Oversized snapshot (> MAX_SNAPSHOT_BYTES) is not stored.
        let mut p2 = Plugin::default();
        p2.handle(1, &join(PEER_SERVER, CLIENT_SERVER), || [1; 8], &mut log);
        p2.handle(2, &join(PEER_CLIENT, CLIENT_SERVER), || [2; 8], &mut log);
        let mut out = Out::new();
        p2.message(
            1,
            Message::new(
                V,
                Body::Snapshot {
                    tick: 200,
                    network_id: 20,
                    kind: snapshot_kind::DATA,
                    size: 0,
                    crc: 0,
                    data: Some(vec![0u8; MAX_SNAPSHOT_BYTES + 1]),
                },
            ),
            &|| [1; 8],
            &mut out,
            &mut log,
        );
        assert!(p2.snapshot.is_none());
        assert!(matches!(
            bodies(&out, 1)[..],
            [Body::Snapshot {
                tick: 200,
                kind: snapshot_kind::CONFIRMATION,
                ..
            }]
        ));

        // Elected new host leaving before re-joining falls back cleanly to HostLeft.
        p2.handle(
            1,
            &snapshot_msg(V, 210, 21, snapshot_kind::DATA, 4, 444, Some(vec![4; 4])),
            || [1; 8],
            &mut log,
        );
        let mig = p2.left(1, &mut log);
        assert_eq!(bodies(&mig, 2).len(), 2);
        assert!(p2.left(2, &mut log).is_empty());
        let out = p2.handle(3, &join(PEER_SERVER, CLIENT_SERVER), || [3; 8], &mut log);
        assert!(matches!(
            bodies(&out, 3)[..],
            [Body::Disconnect {
                reason: SERVER_ALREADY_IN_ROOM
            }]
        ));
    }

    #[test]
    fn host_migration_ignores_stale_reflexive_info_before_rejoin() {
        let mut p = Plugin::with_name("FusionPlugin21".into());
        let mut log = Vec::new();
        p.handle(1, &join21(PEER_SERVER, CLIENT_SERVER), || [1; 8], &mut log);
        p.handle(2, &join21(PEER_CLIENT, CLIENT_SERVER), || [2; 8], &mut log);
        p.handle(3, &join21(PEER_CLIENT, CLIENT_SERVER), || [3; 8], &mut log);
        p.handle(
            1,
            &snapshot_msg(V21, 50, 5, snapshot_kind::DATA, 8, 123, Some(vec![5; 8])),
            || [1; 8],
            &mut log,
        );
        let mig = p.left(1, &mut log);
        assert_eq!(bodies(&mig, 2).len(), 2);
        assert_eq!(bodies(&mig, 3).len(), 1);

        // Stale pre-migration ReflexiveInfo from un-rejoined client 3 while migrating is ignored.
        let out = p.handle(3, &reflexive(3, 0x1111), || [3; 8], &mut log);
        assert!(out.is_empty());

        // New host 2 promotes and reports its ReflexiveInfo; un-rejoined client 3 must NOT receive it.
        let _ = p.handle(2, &join21(PEER_SERVER, CLIENT_SERVER), || [22; 8], &mut log);
        let out = p.handle(2, &reflexive(2, 0x2222), || [22; 8], &mut log);
        assert!(
            bodies(&out, 3).is_empty(),
            "un-rejoined client must not receive new host's ReflexiveInfo"
        );

        // Stale pre-migration ReflexiveInfo from un-rejoined client 3 AFTER host 2 promoted is also ignored.
        let out = p.handle(3, &reflexive(3, 0x1112), || [3; 8], &mut log);
        assert!(
            out.is_empty(),
            "stale ReflexiveInfo from awaiting_rejoin peer must not be forwarded or answered"
        );

        // Once client 3 sends its post-migration Join and fresh ReflexiveInfo, both sides exchange addresses
        // using client 3's new unique_id.
        let _ = p.handle(3, &join21(PEER_CLIENT, CLIENT_SERVER), || [33; 8], &mut log);
        let out = p.handle(3, &reflexive(3, 0x3333), || [33; 8], &mut log);
        assert!(matches!(
            bodies(&out, 2).as_slice(),
            [Body::ReflexiveInfo {
                actor: 3,
                private: [0x3333, 0, 0],
                unique_id: Some(uid),
                ..
            }] if uid.as_slice() == [33; 8]
        ));
        assert!(matches!(
            bodies(&out, 3).as_slice(),
            [Body::ReflexiveInfo {
                actor: 2,
                private: [0x2222, 0, 0],
                ..
            }]
        ));
    }
}
