use super::shared_server::*;
use super::*;

pub(super) struct Peer {
    pub(super) server: bool,
    pub(super) unique_id: [u8; 8],
    pub(super) version: Version,
    pub(super) started: bool,
    pub(super) reflexive: Option<Body>,
    /// This client still waits for the host's addresses.
    pub(super) wants_host_info: bool,
    /// Waiting for this peer's post-host-migration `Join` before sending `Start` or mappings.
    pub(super) awaiting_rejoin: bool,
    /// Shared mode: the player index given in its Join.
    pub(super) player: Option<usize>,
}

/// Latest host-migration snapshot uploaded by the active host.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct StoredSnapshot {
    pub(super) tick: i32,
    pub(super) network_id: u32,
    pub(super) size: i32,
    pub(super) crc: u64,
    pub(super) data: Vec<u8>,
}

/// The plugin of one room.
#[derive(Default)]
pub struct Plugin {
    pub(super) peers: HashMap<i32, Peer>,
    pub(super) topology: RoomTopology,
    /// High-water mark of player indices assigned in this session (monotonic).
    pub(super) player_counter: i32,
    /// The host's network config, as it sent it (Shared mode: the first peer's).
    pub(super) config: Option<String>,
    /// Latest host-migration snapshot uploaded by the current host (bounded by `MAX_SNAPSHOT_BYTES`).
    pub(super) snapshot: Option<StoredSnapshot>,
    /// Fusion 2 Shared: the session's relayed packets, whole (capture.rs below).
    pub(super) capture: Option<Capture>,
    /// The plugin name the room asked for (None = `PLUGIN_NAME`).
    pub(super) plugin_name: Option<String>,
    /// Fusion 2.1 Shared mode: the actor a peer asked to make master client, for the
    /// room to apply (server.rs).
    pub(super) master_request: Option<i32>,
}

impl Plugin {
    pub fn with_name(name: String) -> Plugin {
        Plugin {
            plugin_name: Some(name),
            ..Plugin::default()
        }
    }

    pub(super) fn plugin_name(&self) -> &str {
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

    pub(super) fn message(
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
            } => self.handle_join(
                sender,
                (game_mode, peer_mode, requests),
                (shared_v, v),
                unique,
                out,
                log,
            ),
            Body::NetworkConfig { config, .. } => {
                self.handle_network_config(sender, m.version, config, log);
            }
            Body::ReflexiveInfo {
                public,
                private,
                nat,
                ..
            } => self.handle_reflexive_info(sender, public, private, nat, out),
            Body::Snapshot {
                tick,
                network_id,
                kind,
                size,
                crc,
                data,
            } => self.handle_snapshot(
                sender,
                shared_v,
                (tick, network_id, kind, size, crc),
                data,
                out,
                log,
            ),
            Body::ChangeMasterClient { candidate } if self.topology.is_shared() => {
                // In Fusion Shared mode any active peer may request a master client
                // transfer (room-level master lives in GameServer, not Plugin), but
                // both sender and candidate must be active peers in this room so an
                // unknown/inactive actor cannot overwrite a valid pending request.
                if self.peers.contains_key(&sender) && self.peers.contains_key(&candidate) {
                    log.push(format!("photon: Fusion Shared actor {sender} asks for actor {candidate} as the master client"));
                    self.master_request = Some(candidate);
                } else {
                    log.push(format!("photon: ignoring ChangeMasterClient from actor {sender} for unknown/inactive actor {candidate}"));
                }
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

    fn handle_join(
        &mut self,
        sender: i32,
        (game_mode, peer_mode, requests): (u8, u8, u32),
        (shared_v, v): (Version, Version),
        unique: &impl Fn() -> [u8; 8],
        out: &mut Out,
        log: &mut Vec<String>,
    ) {
        if game_mode == SHARED
            && matches!(
                self.topology,
                RoomTopology::Unassigned | RoomTopology::Shared { .. }
            )
        {
            self.handle_shared_join(
                sender,
                (game_mode, peer_mode, requests),
                shared_v,
                unique,
                out,
                log,
            );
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
            log.push(format!(
                "photon: Fusion room already has a host (actor {host}); refusing actor {sender}"
            ));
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

    fn handle_shared_join(
        &mut self,
        sender: i32,
        (game_mode, peer_mode, requests): (u8, u8, u32),
        shared_v: Version,
        unique: &impl Fn() -> [u8; 8],
        out: &mut Out,
        log: &mut Vec<String>,
    ) {
        if matches!(self.topology, RoomTopology::Unassigned) {
            self.topology = RoomTopology::Shared { server: None };
        }
        let id = unique();
        // The first peer's config gives the session's tick rate.
        let was_server = self.peers.get(&sender).is_some_and(|p| p.server);
        let first = was_server || (self.config.is_none() && !self.peers.values().any(|p| p.server));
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
            if shared_v.protocol >= 7 {
                ""
            } else {
                " (said only by its connection: this protocol's Join has no player)"
            }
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
    }

    fn handle_network_config(
        &mut self,
        sender: i32,
        version: Version,
        config: Option<String>,
        log: &mut Vec<String>,
    ) {
        if crate::config::HookConfig::global().log.photon_trace
            && let Some(cfg) = config.as_deref()
            && (self.plugin_name() != PLUGIN_NAME || version.fusion >= (2, 1, 0))
        {
            let (a, b, c) = version.fusion;
            let flat: String = cfg
                .chars()
                .take(4096)
                .map(|ch| if ch == '\r' || ch == '\n' { ' ' } else { ch })
                .collect();
            log.push(format!(
                "photon: Fusion NetworkConfig from actor {sender} (Fusion {a}.{b}.{c}, plugin '{}', {} chars): {flat}{}",
                self.plugin_name(),
                cfg.len(),
                if cfg.chars().nth(4096).is_some() {
                    " ..."
                } else {
                    ""
                }
            ));
        }
        let shared_first =
            self.topology.is_shared() && self.peers.get(&sender).is_some_and(|p| p.server);
        if self.topology.host() == Some(sender) || (shared_first && self.config.is_none()) {
            self.config = config;
        }
    }

    fn handle_reflexive_info(
        &mut self,
        sender: i32,
        public: [u64; 3],
        private: [u64; 3],
        nat: u8,
        out: &mut Out,
    ) {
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
            if let Some(h) = self.topology.host()
                && let Some(hv) = self.peers.get(&h).map(|p| p.version)
            {
                out.push((h, encode(&Message::new(hv, info))));
            }
            self.send_host_info(sender, out);
        }
    }

    fn handle_snapshot(
        &mut self,
        sender: i32,
        shared_v: Version,
        (tick, network_id, kind, size, crc): (i32, u32, u8, i32, u64),
        data: Option<Vec<u8>>,
        out: &mut Out,
        log: &mut Vec<String>,
    ) {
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

    /// A peer's player index: the one it had (an actor that joins again keeps it), else
    /// the lowest free one.
    pub(super) fn player_for(&mut self, actor: i32, v: Version) -> usize {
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
    pub(super) fn player_counter(&self) -> i32 {
        self.player_counter
    }

    /// Fusion 2.1 Host mode: tells the host which player a client is (by its actor and
    /// unique id), before the client's connection reaches it.
    pub(super) fn send_mapping(&self, client: i32, out: &mut Out) {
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

    pub(super) fn start(&mut self, actor: i32, out: &mut Out) {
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
    pub(super) fn send_host_info(&mut self, client: i32, out: &mut Out) {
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
                    SharedServer::V21(super::super::shared::v21::Server::new(rates, players))
                } else {
                    SharedServer::Classic(super::super::shared::Server::new_v2(rates, players))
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
                    SharedServer::Classic(super::super::shared::Server::new(c.tick_rate, players));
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
