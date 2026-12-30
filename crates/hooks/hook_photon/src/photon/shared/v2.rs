//! Fusion 2's Shared mode simulation layer (Fusion.Runtime 2.0.x), as its client half
//! reads and writes it. Fusion 1 and 2 share the sockets layer (Connect / Accepted, the
//! 14-byte notify header, fragments, acks) and the message envelope; the rest is new.
//!
//! A notify packet's body:
//! - an 8-byte header (SimulationPacketHeader): message count, area-of-interest cells,
//!   object updates, object destroys (a byte each, so at most 255 of each a packet),
//!   then the sender's tick (i32);
//! - the messages (envelopes as in Fusion 1), then padding to a byte;
//! - server to client only: time feedback, four zigzag VarLength(6) values in 1/256 s:
//!   how early the client's ticks arrive (average, deviation) and the packet receive
//!   interval (average, deviation);
//! - destroys: a NetworkId (VarLength 8) each;
//! - object updates: the id as a zigzag VarLength(6) step from the one before (from 0),
//!   a create-header bit, then (with it) header words 1-19, each a presence bit and a
//!   zigzag VarLength(6). Then the changed words: a VarLength(4) step from the word
//!   before (19 after a header, else 0) and a zigzag VarLength(6) value; a 0 step ends
//!   them. Words 0-6 are fixed at creation. An object flagged HasMainNetworkTRSP with 34
//!   words or more keeps its main transform in words 22-28 as one block
//!   (NetworkTransformSerializer): the step lands on 22, then three zigzag VarLength(4)
//!   positions in 1/1024 and a 32-bit compressed rotation; the next step counts from 28.
//!
//! The object header (NetworkObjectHeader, 20 words): 0 Id, 1 WordCount | BehaviourCount
//! << 16, 2-3 Type (NetworkObjectTypeId: a value, and the kind in the low 2 bits of word
//! 3: prefab 0, struct 2, scene object 3), 4 NestingRoot, 5 NestingKey, 6 Flags,
//! 7 InputAuthority, 8 StateAuthority, 9 the receiving player's interest flags, 10-19
//! reserved.
//!
//! Fusion 2 has no global words and no join / leave / scene messages. The server keeps
//! "struct" objects (flag 0x20) that clients read like any other:
//! - 1 RuntimeConfig: tick rates (client, client send, server, server send), server
//!   mode, player count, master client, host player, topology (Shared 2). A client
//!   waits for it before it runs;
//! - 3 SceneInfo and 4 PhysicsInfo, with state authority PlayerRef.MasterClient (-1),
//!   which a Shared client resolves to RuntimeConfig's master client: the master client
//!   writes them;
//! - a PlayerData struct per player (type struct 1): its PlayerRef, player object and
//!   Photon actor. A client's player list is these objects.
//!
//! Internal messages left: SetAlwaysInterested 3, RequestStateAuthority 4 (object,
//! acquire), SetPlayerObject 6 (object), SetAreaOfInterest 7.
//!
//! Reliable data (`SendReliableDataToPlayer` / `SendReliableDataToServer`) travels in
//! unfragmented `NOTIFY_RELIABLE` (kind 8) packets sharing the notify sequence space:
//! a 48-byte little-endian `ReliableId` (64-bit per-connection sequence masked to 32 bits,
//! slice length, total length, 0-based source PlayerId, sender transfer id, target PlayerId
//! where -1 is the server, 16-byte ReliableKey, 4-byte padding) followed by the slice bytes.
//! Each connection reorders incoming slices and assigns its own outgoing sequence; lost
//! packets are re-queued on ack timeout/loss.

mod reliable;
#[cfg(test)]
mod tests;

use super::conn::{PacketClock, record_packet_timing};
use super::*;
pub(super) use reliable::ReliableSlice;

/// Header words.
mod w {
    pub const ID: usize = 0;
    pub const COUNTS: usize = 1;
    pub const TYPE: usize = 2;
    pub const FLAGS: usize = 6;
    pub const STATE_AUTHORITY: usize = 8;
    pub const PLAYER_DATA: usize = 9;
    /// Words before this are fixed at creation (READ_ONLY_WORD_COUNT).
    pub const READ_ONLY: usize = 7;
    pub const HEADER: usize = 20;
    /// NetworkTransformSerializer's block.
    pub const TRSP: usize = 22;
    pub const TRSP_LAST: usize = 28;
    pub const TRSP_MIN_WORDS: usize = 34;
}

/// NetworkObjectHeaderFlags.
mod f {
    pub const HAS_MAIN_TRSP: i32 = 8;
    pub const ALLOW_STATE_AUTHORITY_OVERRIDE: i32 = 0x10;
    pub const STRUCT: i32 = 0x20;
    pub const AREA_OF_INTEREST: i32 = 0x100;
}

/// Internal message types.
mod kind {
    pub const SET_ALWAYS_INTERESTED: i32 = 3;
    pub const REQUEST_STATE_AUTHORITY: i32 = 4;
    pub const SET_PLAYER_OBJECT: i32 = 6;
    pub const SET_AREA_OF_INTEREST: i32 = 7;
}

/// RuntimeConfig's data words (SimulationRuntimeConfig).
mod rc {
    pub const TICK_RATES: usize = 20;
    pub const SERVER_MODE: usize = 24;
    pub const PLAYER_MAX: usize = 25;
    pub const MASTER: usize = 26;
    pub const TOPOLOGY: usize = 28;
    pub const WORDS: usize = 9;
}

const RUNTIME_CONFIG: u32 = 1;
const SCENE_INFO: u32 = 3;
const PHYSICS_INFO: u32 = 4;
/// Ids up to here are Fusion's reserved ones; the server numbers its own after them,
/// far below clients' (their connection counter << 19).
const MAX_RESERVED_ID: u32 = 1023;
/// PlayerRef.MasterClient.
const MASTER_CLIENT: i32 = -1;
/// NetworkObjectTypeId of PlayerData structs (struct 1), and their words: player,
/// player object, actor.
const PLAYER_DATA_TYPE: (i32, i32) = (1, 2);
const PLAYER_DATA_WORDS: usize = 3;
/// SimulationModes.Server and Topologies.Shared.
const SERVER_MODE_SERVER: i32 = 1;
const TOPOLOGY_SHARED: i32 = 2;
/// Counts in the packet header are bytes.
const PER_PACKET: usize = 255;

/// Fusion 2's server state.
pub(in crate::photon) struct State {
    /// Resolved tick rates: client, client send, server, server send.
    rates: [u32; 4],
    next_id: u32,
    parse_failures: u32,
    /// The scene info as last logged.
    scene: Vec<i32>,
    /// (player, object) pairs whose refused writes were logged, once each.
    refused: std::collections::HashSet<(i32, u32)>,
}

impl State {
    /// Client ticks per server tick (`rates[0] / rates[2]`).
    pub(in crate::photon) fn tick_step(&self) -> i32 {
        (self.rates[0] / self.rates[2]).max(1) as i32
    }
}

/// The packet header.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Head {
    messages: u8,
    cells: u8,
    updates: u8,
    destroys: u8,
    tick: i32,
}

impl Head {
    fn read(r: &mut BitReader) -> Option<Head> {
        Some(Head {
            messages: r.u8()?,
            cells: r.u8()?,
            updates: r.u8()?,
            destroys: r.u8()?,
            tick: r.u32()? as i32,
        })
    }
    fn bytes(&self) -> [u8; 8] {
        let t = self.tick.to_le_bytes();
        [
            self.messages,
            self.cells,
            self.updates,
            self.destroys,
            t[0],
            t[1],
            t[2],
            t[3],
        ]
    }
}

/// Whether an object's words 22-28 go as the transform block.
fn trsp(flags: i32, words: usize) -> bool {
    flags & f::HAS_MAIN_TRSP != 0 && words >= w::TRSP_MIN_WORDS
}

/// Seconds as TimeFeedback carries them: zigzag of the value in 1/256, rounded half
/// away from zero (Maths' float to fixed point).
fn fixed(v: f64) -> u64 {
    let x = v * 256.0;
    zigzag(i64::from((x + if x < 0.0 { -0.5 } else { 0.5 }) as i32))
}

impl Object {
    fn new_v2(words: Vec<i32>) -> Object {
        let n = words.len();
        Object {
            words,
            changed: vec![0; n],
            authority_tick: 0,
            authority_at: w::STATE_AUTHORITY,
            flags_at: w::FLAGS,
        }
    }

    /// A struct object of the server's: `data` words after the header.
    fn struct_v2(id: u32, data: usize, ty: (i32, i32), authority: i32) -> Object {
        let n = w::HEADER + data;
        let mut words = vec![0; n];
        let set = |w: &mut [i32], idx: usize, val: i32| {
            if let Some(slot) = w.get_mut(idx) {
                *slot = val;
            }
        };
        set(&mut words, w::ID, id as i32);
        set(&mut words, w::COUNTS, n as i32);
        set(&mut words, w::TYPE, ty.0);
        set(&mut words, w::TYPE + 1, ty.1);
        set(&mut words, w::FLAGS, f::STRUCT);
        set(&mut words, w::STATE_AUTHORITY, authority);
        Object::new_v2(words)
    }
}

/// Resolved tick rates from a TickRateSelection: Fusion's tables give each client
/// rate its lower send and server rates; index 0 (what games leave) is the client
/// rate itself, and a higher index is taken as halving it again.
pub fn resolve_rates(client: u32, server: u32, client_send: u32, server_send: u32) -> [u32; 4] {
    let at = |i: u32| (client >> i.min(8)).max(1);
    [client, at(client_send), at(server), at(server_send)]
}

impl Server {
    /// Fusion 2's server, with the session's resolved tick rates.
    pub fn new_v2(rates: [u32; 4], players: usize) -> Server {
        let rates = rates.map(|r| r.clamp(1, 1000));
        let mut s = Server::new(rates[2], players);
        s.v2 = Some(State {
            rates,
            next_id: MAX_RESERVED_ID + 1,
            parse_failures: 0,
            scene: Vec::new(),
            refused: Default::default(),
        });
        s
    }

    pub(super) fn joined_v2(&mut self, actor: i32) {
        let Some(rates) = self.v2.as_ref().map(|v| v.rates) else {
            return;
        };
        let tick = self.core.tick + 1;
        if !self.objects.contains_key(&RUNTIME_CONFIG) {
            let mut c = Object::struct_v2(RUNTIME_CONFIG, rc::WORDS, (0, 0), 0);
            for (i, r) in rates.iter().enumerate() {
                c.set(rc::TICK_RATES + i, *r as i32, tick);
            }
            c.set(rc::SERVER_MODE, SERVER_MODE_SERVER, tick);
            c.set(rc::PLAYER_MAX, self.core.players as i32, tick);
            c.set(rc::TOPOLOGY, TOPOLOGY_SHARED, tick);
            self.objects.insert(RUNTIME_CONFIG, c);
            // Their state authority is the master client, whoever that is at the time.
            self.objects.insert(
                SCENE_INFO,
                Object::struct_v2(SCENE_INFO, 13, (0, 0), MASTER_CLIENT),
            );
            self.objects.insert(
                PHYSICS_INFO,
                Object::struct_v2(PHYSICS_INFO, 10, (0, 0), MASTER_CLIENT),
            );
            self.log.push(format!(
                "photon: Fusion 2 Shared: runtime config (tick rates client {} / send {}, server {} / send {}; {} players), scene info and physics info objects up",
                rates[0], rates[1], rates[2], rates[3], self.core.players
            ));
        }
        let Some(mut id) = self.v2.as_ref().map(|v| v.next_id) else {
            return;
        };
        while id <= MAX_RESERVED_ID || self.objects.contains_key(&id) {
            id = id.wrapping_add(1);
        }
        if let Some(v2) = self.v2.as_mut() {
            v2.next_id = id.wrapping_add(1);
        }
        let Some(c) = self.conns.get_mut(&actor) else {
            return;
        };
        c.player_data = id;
        let raw = c.raw_player();
        let mut o = Object::struct_v2(id, PLAYER_DATA_WORDS, PLAYER_DATA_TYPE, 0);
        o.set(w::HEADER, raw, tick);
        o.set(w::HEADER + 2, actor, tick);
        self.objects.insert(id, o);
        self.log.push(format!(
            "photon: Fusion 2 Shared: player {} (actor {actor}) has player data object {id}",
            raw - 1
        ));
        self.sync_master_v2();
    }

    pub(super) fn left_v2(&mut self, c: &Conn) {
        if c.player_data != 0 {
            self.destroy(c.player_data, None);
        }
        self.sync_master_v2();
    }

    /// RuntimeConfig's master client follows the room's.
    pub(super) fn sync_master_v2(&mut self) {
        let raw = self.master_raw();
        let tick = self.core.tick + 1;
        let Some(o) = self.objects.get_mut(&RUNTIME_CONFIG) else {
            return;
        };
        if o.words.get(rc::MASTER).copied() != Some(raw) {
            o.set(rc::MASTER, raw, tick);
            // Objects owned by MasterClient now belong to the new master, who needs what
            // changed up to now.
            for o in self
                .objects
                .values_mut()
                .filter(|o| o.authority() == MASTER_CLIENT)
            {
                o.authority_tick = tick;
            }
            let actor = self
                .conns
                .iter()
                .find(|(_, c)| c.raw_player() == raw)
                .map(|(a, _)| *a);
            let who = self.core.master_who(raw, actor);
            self.log
                .push(format!("photon: Fusion 2 Shared: master client is {who}"));
        }
    }

    /// The master client's PlayerRef: the room's master; while that one isn't connected
    /// to Fusion, the one RuntimeConfig names if it still is, else the first player. A
    /// session without one has nobody to write its scene.
    pub(super) fn master_raw(&self) -> i32 {
        let named = self
            .objects
            .get(&RUNTIME_CONFIG)
            .and_then(|o| o.words.get(rc::MASTER).copied())
            .unwrap_or(0);
        self.core.resolve_master_raw(
            named,
            self.conns.get(&self.core.master).map(Conn::raw_player),
            self.conns.values().map(Conn::raw_player),
        )
    }

    /// The scene info's data words, for the status line.
    pub(super) fn scene_v2(&self) -> String {
        match self.objects.get(&SCENE_INFO) {
            Some(o) => format!("{:?}", o.words.get(w::HEADER..).unwrap_or_default()),
            None => "-".into(),
        }
    }

    // -------------------------------------------------------------- what clients send

    pub(super) fn body_v2(
        &mut self,
        actor: i32,
        body: &[u8],
        now: i64,
        master: i32,
        out: &mut Out,
    ) {
        let mut r = BitReader::new(body);
        let mut last = 0u32;
        let parsed = (|| {
            let head = Head::read(&mut r)?;
            r.align();
            let mut got = Vec::new();
            for _ in 0..head.messages {
                got.push(Message::read(&mut r)?);
            }
            r.align();
            Some((head, got))
        })();
        let Some((head, got)) = parsed else {
            self.parse_failed(actor, "its header or messages", r.pos(), body.len(), None);
            return;
        };
        self.timing_v2(actor, head.tick, now);
        if self.state_v2(actor, &mut r, head, &mut last).is_none() {
            self.parse_failed(actor, "its objects", r.pos(), body.len(), Some(last));
        }
        for m in got {
            self.incoming(actor, m, master, out);
        }
    }

    fn parse_failed(&mut self, actor: i32, part: &str, at: usize, len: usize, object: Option<u32>) {
        let Some(s) = self.v2.as_mut() else { return };
        RoomCore::log_parse_failed(
            &mut self.log,
            "Fusion 2 Shared",
            &mut s.parse_failures,
            actor,
            part,
            "bit",
            at,
            len * 8,
            object,
        );
    }

    /// The client's tick against the session clock, for the time feedback.
    fn timing_v2(&mut self, actor: i32, tick: i32, now: i64) {
        if tick <= 0 {
            return;
        }
        let started = self.core.started_ms.unwrap_or(now);
        let client_tick_ms = self.tick_ms() / f64::from(self.tick_step());
        let Some(c) = self.conns.get_mut(&actor) else {
            return;
        };
        record_packet_timing(
            &mut c.input_tick,
            &mut c.input_offset,
            &mut c.packet_interval,
            &mut c.last_packet_ms,
            std::iter::once(tick),
            PacketClock {
                started_ms: started,
                tick_ms: client_tick_ms,
                now,
            },
        );
    }

    fn state_v2(
        &mut self,
        actor: i32,
        r: &mut BitReader,
        head: Head,
        last: &mut u32,
    ) -> Option<()> {
        let raw = self.conns.get(&actor)?.raw_player();
        let master_raw = self.master_raw();
        let may_write =
            |authority: i32| authority == raw || (authority == MASTER_CLIENT && raw == master_raw);
        let mut destroys = Vec::new();
        for _ in 0..head.destroys {
            destroys.push(r.varlen(8)? as u32);
        }
        let tick = self.core.tick + 1;
        let mut id: i64 = 0;
        for _ in 0..head.updates {
            id = id.checked_add(unzigzag(r.varlen(6)?))?;
            let oid = u32::try_from(id).ok()?;
            *last = oid;
            let header = if r.bool()? {
                let mut h = [0i32; w::HEADER];
                h[w::ID] = oid as i32;
                for v in h.iter_mut().skip(1) {
                    if r.bool()? {
                        *v = unzigzag(r.varlen(6)?) as i32;
                    }
                }
                Some(h)
            } else {
                None
            };
            // The object's size and transform block: its header, or the object kept. One
            // never heard of can't be read past (where its words end depends on them).
            let (count, block) = match (&header, self.objects.get(&oid)) {
                (_, Some(o)) => (o.words.len(), trsp(o.flags(), o.words.len())),
                (Some(h), None) => {
                    let n = (h[w::COUNTS] & 0xffff) as usize;
                    (n, trsp(h[w::FLAGS], n))
                }
                (None, None) => return None,
            };
            let mut words = Vec::new();
            let mut at = if header.is_some() { w::HEADER - 1 } else { 0 };
            loop {
                let step = r.varlen(4)? as u32 as i32;
                if step <= 0 {
                    break;
                }
                at = at.checked_add(step as usize)?;
                if at >= count {
                    return None;
                }
                if at < w::READ_ONLY {
                    r.varlen(6)?;
                    continue;
                }
                if block && (w::TRSP..=w::TRSP_LAST).contains(&at) {
                    if at != w::TRSP {
                        return None;
                    }
                    for k in 0..3 {
                        words.push((w::TRSP + k, unzigzag(r.varlen(4)?) as i32));
                    }
                    words.push((w::TRSP + 3, r.u32()? as i32));
                    at = w::TRSP_LAST;
                    continue;
                }
                words.push((at, unzigzag(r.varlen(6)?) as i32));
            }
            // A header sent again must match the one kept: its size and flags decide how
            // this server reads and writes the object's words.
            if let (Some(h), Some(o)) = (&header, self.objects.get(&oid)) {
                let oc = o.words.get(w::COUNTS).copied().unwrap_or(0);
                let of = o.words.get(w::FLAGS).copied().unwrap_or(0);
                if h[w::COUNTS] != oc || h[w::FLAGS] != of {
                    let (was, now) = ((oc, of), (h[w::COUNTS], h[w::FLAGS]));
                    if let Some(s) = self.v2.as_mut()
                        && s.refused.len() < 512
                        && s.refused.insert((-raw, oid))
                    {
                        self.log.push(format!(
                            "photon: Fusion 2 Shared: player {} sent object {oid}'s header again with words/flags {now:?}, kept {was:?} (logged once per object)",
                            raw - 1
                        ));
                    }
                }
            }
            if !self.objects.contains_key(&oid) {
                let Some(h) = header else { continue };
                if oid <= MAX_RESERVED_ID || !self.room_for(count) {
                    continue;
                }
                let mut ws = vec![0; count];
                if let Some(dst) = ws.get_mut(..w::HEADER) {
                    dst.copy_from_slice(&h);
                }
                if let Some(slot) = ws.get_mut(w::PLAYER_DATA) {
                    *slot = 0;
                }
                // The creator holds state authority (or the master client, for an object it
                // gives the master client), until it says otherwise.
                let a = h[w::STATE_AUTHORITY];
                if let Some(slot) = ws.get_mut(w::STATE_AUTHORITY) {
                    *slot = if a == MASTER_CLIENT && raw == master_raw {
                        MASTER_CLIENT
                    } else {
                        raw
                    };
                }
                let mut obj = Object::new_v2(ws);
                obj.authority_tick = tick;
                self.objects.insert(oid, obj);
                if let Some(c) = self.conns.get_mut(&actor) {
                    c.objects.insert(
                        oid,
                        Sent {
                            tick,
                            create_unconfirmed: false,
                            create_in_flight: false,
                        },
                    );
                }
            }
            let Some(o) = self.objects.get_mut(&oid) else {
                continue;
            };
            if !may_write(o.authority()) {
                // The server's own structs come back from every client unchanged (Fusion
                // writes them all); only a player writing another's object is news.
                let authority = o.authority();
                if let Some(s) = self.v2.as_mut()
                    && authority != 0
                    && !words.is_empty()
                    && s.refused.len() < 512
                    && s.refused.insert((raw, oid))
                {
                    self.log.push(format!(
                        "photon: Fusion 2 Shared: player {} wrote object {oid}, whose state authority is {authority}; not taken (logged once per object)",
                        raw - 1
                    ));
                }
                continue;
            }
            let scene = oid == SCENE_INFO;
            for (i, v) in words {
                // The state authority only moves on requests; the interest word is the
                // server's, per receiver.
                if i != w::STATE_AUTHORITY && i != w::PLAYER_DATA {
                    o.set(i, v, tick);
                }
            }
            if scene {
                let now = o.words.get(w::HEADER..).unwrap_or_default();
                if let Some(s) = self.v2.as_mut()
                    && s.scene.as_slice() != now
                {
                    s.scene.clear();
                    s.scene.extend_from_slice(now);
                    self.log.push(format!(
                        "photon: Fusion 2 Shared: scene info from player {} is {now:?}",
                        raw - 1
                    ));
                }
            }
        }
        for id in destroys {
            // The server's own objects are its own: no player destroys them.
            let ours = id <= MAX_RESERVED_ID || self.conns.values().any(|c| c.player_data == id);
            let Some(authority) = self.objects.get(&id).map(|o| o.authority()) else {
                continue;
            };
            if !ours && (authority == 0 || may_write(authority)) {
                self.destroy(id, Some(actor));
            } else {
                // The player has dropped it, but the others keep it and this server goes on
                // sending it to that player too.
                self.log.push(format!(
                    "photon: Fusion 2 Shared: player {} destroyed object {id}, whose state authority is {authority}{}; not taken",
                    raw - 1,
                    if ours { " (the server's own)" } else { "" }
                ));
            }
        }
        Some(())
    }

    pub(super) fn internal_v2(&mut self, actor: i32, k: i32, m: &Message, _master: i32) {
        let Some((raw, pd)) = self
            .conns
            .get(&actor)
            .map(|c| (c.raw_player(), c.player_data))
        else {
            return;
        };
        let master_raw = self.master_raw();
        let tick = self.core.tick + 1;
        match k {
            kind::REQUEST_STATE_AUTHORITY => {
                let (Some(id), Some(acquire)) = (m.i32_at(4), m.i32_at(8)) else {
                    return;
                };
                let id = id as u32;
                let ours =
                    id <= MAX_RESERVED_ID || self.conns.values().any(|c| c.player_data == id);
                if ours {
                    return;
                }
                let Some(o) = self.objects.get_mut(&id) else {
                    return;
                };
                let now = o.authority();
                let mine = now == raw || (now == MASTER_CLIENT && raw == master_raw);
                let next = if acquire != 0 {
                    if now == 0 || mine || o.flags() & f::ALLOW_STATE_AUTHORITY_OVERRIDE != 0 {
                        // A master client object stays the master client's.
                        if now == MASTER_CLIENT && mine {
                            now
                        } else {
                            raw
                        }
                    } else {
                        now
                    }
                } else if now == raw {
                    0
                } else {
                    now
                };
                if next != now {
                    o.set_authority(next, tick);
                    self.log.push(format!("photon: Fusion 2 Shared: object {id}'s state authority {now} -> {next} (asked by player {})", raw - 1));
                } else if acquire != 0 && !mine {
                    self.log.push(format!(
                        "photon: Fusion 2 Shared: player {} may not take object {id} from {now}",
                        raw - 1
                    ));
                }
            }
            kind::SET_PLAYER_OBJECT => {
                let Some(obj) = m.i32_at(4) else { return };
                if let Some(o) = self.objects.get_mut(&pd) {
                    o.set(w::HEADER + 1, obj, tick);
                    self.log.push(format!(
                        "photon: Fusion 2 Shared: player {}'s player object is {obj}",
                        raw - 1
                    ));
                }
            }
            // Interest management isn't done: everyone gets every object.
            kind::SET_ALWAYS_INTERESTED | kind::SET_AREA_OF_INTEREST => {}
            other => self.log.push(format!(
                "photon: Fusion 2 Shared: internal message {other} from player {} not served",
                raw - 1
            )),
        }
    }

    // -------------------------------------------------------------- what the server sends

    pub(super) fn send_state_v2(&mut self, actor: i32, out: &mut Out) {
        let tick = self.core.tick;
        let master_raw = self.master_raw();
        let Some(c) = self.conns.get_mut(&actor) else {
            return;
        };
        let raw = c.raw_player();
        let mut head = Head {
            tick,
            ..Head::default()
        };
        let mut wr = BitWriter::default();
        wr.u64(0);
        // Messages.
        let mut messages = Vec::new();
        while let Some(m) = c.out.front() {
            if messages.len() >= PER_PACKET {
                break;
            }
            if !messages.is_empty() {
                let mut probe = BitWriter::default();
                m.write(&mut probe);
                if wr.bit_len() + probe.bit_len() > MESSAGE_BITS {
                    break;
                }
            }
            let Some(m) = c.out.pop_front() else { break };
            m.write(&mut wr);
            messages.push(m);
        }
        wr.pad();
        head.messages = messages.len() as u8;
        for v in [
            c.input_offset.val,
            c.input_offset.dev,
            c.packet_interval.val,
            c.packet_interval.dev,
        ] {
            wr.varlen(fixed(v), 6);
        }
        let n = c.destroys.len().min(PER_PACKET);
        let destroys: Vec<u32> = if n == 0 {
            Vec::new()
        } else if n == c.destroys.len() {
            std::mem::take(&mut c.destroys)
        } else {
            c.destroys.drain(..n).collect()
        };
        for &id in &destroys {
            wr.varlen(u64::from(id), 8);
        }
        head.destroys = n as u8;
        // Objects: the server's structs (the lowest ids) first, then dynamic objects from a
        // rotating cursor so >255 objects or >4 KB/tick churn can't starve higher-id objects.
        let state_at = wr.bit_len();
        let mut sent = Vec::new();
        let mut prev_id: i64 = 0;
        let mut hit_budget = false;
        let mut last_dynamic = c.object_cursor;
        for (id, o) in rotating_objects(&self.objects, MAX_RESERVED_ID, c.object_cursor) {
            if sent.len() >= PER_PACKET || wr.bit_len() - state_at >= OBJECT_BITS {
                hit_budget = true;
                break;
            }
            let s = c.objects.entry(*id).or_insert(Sent {
                tick: 0,
                create_unconfirmed: true,
                create_in_flight: false,
            });
            if s.tick == tick || (s.create_unconfirmed && s.create_in_flight) {
                if *id > MAX_RESERVED_ID {
                    last_dynamic = *id;
                }
                continue;
            }
            let create = s.create_unconfirmed;
            let owner = o.authority() == raw
                || (o.authority() == MASTER_CLIENT && raw == master_raw && raw != 0);
            let since = if create { 0 } else { s.tick };
            let word_due = |i: usize, t: i32| {
                t > since
                    && !(owner
                        && !create
                        && i != w::STATE_AUTHORITY
                        && (i < w::HEADER || t > o.authority_tick))
            };
            let has_update = o
                .changed
                .iter()
                .enumerate()
                .skip(w::READ_ONLY)
                .any(|(i, &t)| i != w::PLAYER_DATA && word_due(i, t));
            if !has_update && !(create && s.tick == 0) {
                s.tick = tick;
                if *id > MAX_RESERVED_ID {
                    last_dynamic = *id;
                }
                continue;
            }
            wr.varlen(zigzag(i64::from(*id) - prev_id), 6);
            prev_id = i64::from(*id);
            wr.bool(create);
            if create {
                for (i, &word) in o.words.iter().enumerate().take(w::HEADER).skip(1) {
                    let v = if i == w::PLAYER_DATA {
                        // Nobody is out of interest here.
                        i32::from(o.flags() & f::AREA_OF_INTEREST != 0)
                    } else {
                        word
                    };
                    wr.bool(v != 0);
                    if v != 0 {
                        wr.varlen(zigzag(i64::from(v)), 6);
                    }
                }
            }
            let block = trsp(o.flags(), o.words.len());
            let mut prev = if create { w::HEADER - 1 } else { 0 };
            let mut i = if create { w::HEADER } else { w::READ_ONLY };
            while let Some(&val) = o.words.get(i) {
                if block && i == w::TRSP {
                    if o.changed
                        .get(w::TRSP..=w::TRSP_LAST)
                        .is_some_and(|ch| ch.iter().any(|&t| word_due(w::TRSP, t)))
                    {
                        wr.varlen((w::TRSP - prev) as u64, 4);
                        for k in 0..3 {
                            wr.varlen(
                                zigzag(i64::from(o.words.get(w::TRSP + k).copied().unwrap_or(0))),
                                4,
                            );
                        }
                        wr.u32(o.words.get(w::TRSP + 3).copied().unwrap_or(0) as u32);
                        prev = w::TRSP_LAST;
                    }
                    i = w::TRSP_LAST + 1;
                    continue;
                }
                if i != w::PLAYER_DATA && o.changed.get(i).is_some_and(|&ch| word_due(i, ch)) {
                    wr.varlen((i - prev) as u64, 4);
                    wr.varlen(zigzag(i64::from(val)), 6);
                    prev = i;
                }
                i += 1;
            }
            wr.varlen(0, 4);
            // A lost create is sent again whichever of its packets went missing.
            sent.push((*id, if create { 0 } else { s.tick }));
            if create {
                s.create_in_flight = true;
            }
            s.tick = tick;
            if *id > MAX_RESERVED_ID {
                last_dynamic = *id;
            }
        }
        c.object_cursor = if hit_budget { last_dynamic } else { 0 };
        head.updates = sent.len() as u8;
        if let Some(dst) = wr.data.get_mut(..8) {
            dst.copy_from_slice(&head.bytes());
        }
        self.send_notify(
            actor,
            &wr.data,
            Envelope {
                seq: 0,
                objects: sent,
                destroys,
                messages,
                globals: None,
                reliable: None,
            },
            out,
        );
    }
}
