use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::{IpAddr, SocketAddr};

use super::super::enet::Peer;
use super::super::message::Proto;
use super::super::value::*;
use super::{
    EMPTY_ROOM_TTL_MAX, PENDING_GAME_TTL, Player, Role, err, flag, is_custom, prop, socket_role,
};
use crate::util::crypto::Aes256;

pub(super) type AppKey = (String, String);
pub(super) type LobbyKey = (AppKey, String, u8);
pub(super) type GameKey = (AppKey, String);

pub(super) struct Persist {
    pub(super) app: AppKey,
    pub(super) user_id: String,
    pub(super) secret: Option<[u8; 32]>,
    pub(super) invite: Option<GameKey>,
    pub(super) refs: u32,
    pub(super) released: i64,
}

pub(super) struct Conn {
    pub(super) sock: usize,
    pub(super) addr: SocketAddr,
    pub(super) enet: Peer,
    pub(super) proto: Option<Proto>,
    pub(super) init_app: String,
    pub(super) aes: Option<Aes256>,
    pub(super) token: Option<String>,
    pub(super) user_id: String,
    pub(super) app: Option<AppKey>,
    pub(super) lobby: Option<LobbyKey>,
    pub(super) pending_list: BTreeMap<String, Option<Table>>,
    pub(super) game: Option<GameKey>,
    pub(super) actor: i32,
    pub(super) left: bool,
    pub(super) kill_at: Option<i64>,
}

impl Conn {
    pub(super) fn role(&self) -> Role {
        socket_role(self.sock).0
    }
}

pub(super) struct Actor {
    pub(super) conn: u64,
    pub(super) nr: i32,
    pub(super) props: Table,
    pub(super) groups: [u64; 4],
    pub(super) user_id: String,
    pub(super) ip: IpAddr,
    /// The PeerParty player it joined as (`Config::player`), if known: only that
    /// player may take it back.
    pub(super) player: Option<Player>,
    /// Inactive until then (its client left with a PlayerTTL); `conn` is 0 meanwhile.
    pub(super) inactive_until: Option<i64>,
}

impl Actor {
    pub(super) fn in_group(&self, g: u8) -> bool {
        g == 0 || self.groups[(g / 64) as usize] & (1 << (g % 64)) != 0
    }
}

#[derive(Clone)]
pub(super) struct Cached {
    pub(super) code: u8,
    pub(super) sender: i32,
    pub(super) data: Option<Value>,
    /// `data`'s size, for `CACHE_BYTES`.
    pub(super) weight: usize,
    pub(super) channel: u8,
    pub(super) reliable: bool,
}

pub(super) struct Game {
    pub(super) lobby: LobbyKey,
    pub(super) created: bool,
    pub(super) open: bool,
    pub(super) visible: bool,
    pub(super) max_players: u8,
    pub(super) player_ttl: i32,
    pub(super) empty_ttl: i32,
    pub(super) master: i32,
    pub(super) last_actor: i32,
    pub(super) flags: u32,
    pub(super) custom: Table,
    pub(super) lobby_props: Vec<String>,
    pub(super) actors: Vec<Actor>,
    pub(super) expected: HashMap<String, i64>,
    pub(super) cache: Vec<Cached>,
    pub(super) keep_until: i64,
    /// Rooms that asked for Photon's Fusion plugin get PeerParty's (fusion.rs).
    pub(super) fusion: Option<super::super::fusion::Plugin>,
}

impl Game {
    pub(super) fn new(lobby: LobbyKey, now: i64) -> Game {
        Game {
            lobby,
            created: false,
            open: true,
            visible: true,
            max_players: 0,
            player_ttl: 0,
            empty_ttl: 0,
            master: 1,
            last_actor: 0,
            flags: flag::CHECK_USER_ON_JOIN | flag::DELETE_CACHE_ON_LEAVE,
            custom: Vec::new(),
            lobby_props: Vec::new(),
            actors: Vec::new(),
            expected: HashMap::new(),
            cache: Vec::new(),
            keep_until: now + PENDING_GAME_TTL,
            fusion: None,
        }
    }

    pub(super) fn count(&self) -> u8 {
        self.actors.len().min(255) as u8
    }

    pub(super) fn actor(&self, nr: i32) -> Option<&Actor> {
        self.actors.iter().find(|a| a.nr == nr)
    }

    pub(super) fn actor_ids(&self) -> Vec<i32> {
        self.actors.iter().map(|a| a.nr).collect()
    }

    /// Luxon `Game::get_game_props`.
    pub(super) fn props(&self) -> Table {
        let mut t = self.custom.clone();
        table_set(
            &mut t,
            Value::Byte(prop::MAX_PLAYERS),
            Value::Byte(self.max_players),
        );
        table_set(
            &mut t,
            Value::Byte(prop::IS_VISIBLE),
            Value::Bool(self.visible),
        );
        table_set(&mut t, Value::Byte(prop::IS_OPEN), Value::Bool(self.open));
        table_set(
            &mut t,
            Value::Byte(prop::PLAYER_TTL),
            Value::Int(self.player_ttl),
        );
        table_set(
            &mut t,
            Value::Byte(prop::EMPTY_ROOM_TTL),
            Value::Int(self.empty_ttl),
        );
        table_set(
            &mut t,
            Value::Byte(prop::MASTER_CLIENT_ID),
            Value::Int(self.master),
        );
        table_set(
            &mut t,
            Value::Byte(prop::LOBBY_PROPERTIES),
            Value::Strs(self.lobby_props.clone()),
        );
        table_set(
            &mut t,
            Value::Byte(prop::PLAYER_COUNT),
            Value::Byte(self.count()),
        );
        t
    }

    /// Luxon `Game::get_lobby_game_props`, plus 243 (int MaxPlayers) when known.
    pub(super) fn lobby_view(&self) -> Table {
        let mut t = vec![
            (Value::Byte(prop::PLAYER_COUNT), Value::Byte(self.count())),
            (Value::Byte(prop::IS_OPEN), Value::Bool(self.open)),
            (
                Value::Byte(prop::MAX_PLAYERS),
                Value::Byte(self.max_players),
            ),
        ];
        if let Some(v) = table_get(&self.custom, &Value::Byte(prop::MAX_PLAYERS_INT)) {
            t.push((Value::Byte(prop::MAX_PLAYERS_INT), v.clone()));
        }
        for k in &self.lobby_props {
            let key = Value::Str(k.clone());
            if let Some(v) = table_get(&self.custom, &key) {
                t.push((key, v.clone()));
            }
        }
        t
    }

    pub(super) fn prop(&self, k: &Value) -> Option<Value> {
        if let Value::Byte(b) = k {
            let v = match *b {
                prop::MAX_PLAYERS => Value::Byte(self.max_players),
                prop::IS_VISIBLE => Value::Bool(self.visible),
                prop::IS_OPEN => Value::Bool(self.open),
                prop::PLAYER_TTL => Value::Int(self.player_ttl),
                prop::EMPTY_ROOM_TTL => Value::Int(self.empty_ttl),
                prop::MASTER_CLIENT_ID => Value::Int(self.master),
                prop::LOBBY_PROPERTIES => Value::Strs(self.lobby_props.clone()),
                prop::PLAYER_COUNT => Value::Byte(self.count()),
                _ => return table_get(&self.custom, k).cloned(),
            };
            return Some(v);
        }
        table_get(&self.custom, k).cloned()
    }

    /// Luxon `Game::expect_game_props`: every expected value must match (a missing
    /// property matches null).
    /// A lobby property by name, for SQL filters.
    pub(super) fn sql_prop(&self, name: &str) -> Option<Value> {
        self.custom
            .iter()
            .find(|(k, _)| matches!(k, Value::Str(s) if s.eq_ignore_ascii_case(name)))
            .map(|(_, v)| v.clone())
    }

    pub(super) fn matches(&self, expected: &Table) -> bool {
        expected.iter().all(|(k, v)| match self.prop(k) {
            Some(have) => same(&have, v),
            None => v.is_null(),
        })
    }

    /// What `custom` would hold once `apply(update)` ran, without changing anything.
    pub(super) fn custom_after(&self, update: &Table) -> Table {
        let delete_null = self.flags & flag::DELETE_NULL_PROPS != 0;
        let mut custom = self.custom.clone();
        for (k, v) in update {
            if !is_custom(k) {
                continue;
            }
            if v.is_null() && delete_null {
                table_remove(&mut custom, k);
            } else {
                table_set(&mut custom, k.clone(), v.clone());
            }
        }
        custom
    }

    /// Luxon `Game::insert_game_props`. Returns (lobby list changed, became invisible).
    pub(super) fn apply(&mut self, update: &Table) -> (bool, bool) {
        let delete_null = self.flags & flag::DELETE_NULL_PROPS != 0;
        let (mut list, mut hidden) = (false, false);
        for (k, v) in update {
            match (k, v) {
                // A byte from older clients; Photon Realtime 4.1.6+ (`RoomOptions.MaxPlayers`
                // is an int there; Fusion 1.1's) sends an int.
                (Value::Byte(prop::MAX_PLAYERS), v) => {
                    if let Some(n) = v.as_i64() {
                        let n = n.clamp(0, 255) as u8;
                        list |= self.max_players != n;
                        self.max_players = n;
                    }
                }
                (Value::Byte(prop::IS_VISIBLE), Value::Bool(b)) => {
                    hidden |= self.visible && !*b;
                    list |= !self.visible && *b;
                    self.visible = *b;
                }
                (Value::Byte(prop::IS_OPEN), Value::Bool(b)) => {
                    list |= self.open != *b;
                    self.open = *b;
                }
                (Value::Byte(prop::PLAYER_TTL), v) => {
                    if let Some(n) = v.as_i32() {
                        self.player_ttl = n;
                    }
                }
                (Value::Byte(prop::EMPTY_ROOM_TTL), v) => {
                    if let Some(n) = v.as_i32() {
                        self.empty_ttl = n.min(EMPTY_ROOM_TTL_MAX);
                    }
                }
                (Value::Byte(prop::MASTER_CLIENT_ID), v) => {
                    if let Some(n) = v.as_i32() {
                        if self.actor(n).is_some() {
                            self.master = n;
                        }
                    }
                }
                (Value::Byte(prop::LOBBY_PROPERTIES), Value::Strs(l)) => {
                    self.lobby_props = l.clone();
                    list = true;
                }
                (k, _) if !is_custom(k) => {}
                (k, v) => {
                    if let Value::Str(s) = k {
                        list |= self.lobby_props.contains(s);
                    }
                    if v.is_null() && delete_null {
                        table_remove(&mut self.custom, k);
                    } else {
                        table_set(&mut self.custom, k.clone(), v.clone());
                    }
                }
            }
        }
        (list, hidden)
    }

    /// Luxon `Game::validate_join`, with expected users that expire and the
    /// CheckUserOnJoin relaxation for different IP addresses (see the module docs).
    pub(super) fn validate_join(
        &self,
        user: &str,
        ip: IpAddr,
        now: i64,
    ) -> Result<(), (i16, &'static str)> {
        if !self.created {
            return Err((err::GAME_DOES_NOT_EXIST, "Game does not exist"));
        }
        if !self.open {
            return Err((err::GAME_CLOSED, "Game is closed"));
        }
        let reserved = self
            .expected
            .iter()
            .filter(|(u, t)| **t > now && u.as_str() != user)
            .count();
        if self.max_players > 0 && self.actors.len() + reserved + 1 > self.max_players as usize {
            return Err((err::GAME_FULL, "Game is full"));
        }
        if self.actors.len() + 1 > 254 {
            return Err((err::ACTOR_LIST_FULL, "Game is full"));
        }
        if self.flags & flag::CHECK_USER_ON_JOIN != 0
            && self
                .actors
                .iter()
                .any(|a| a.user_id == user && a.ip == ip && a.inactive_until.is_none())
        {
            return Err((err::ALREADY_JOINED, "Game already joined"));
        }
        if !user.is_empty()
            && self
                .actors
                .iter()
                .any(|a| a.user_id == user && a.inactive_until.is_some())
        {
            return Err((err::FOUND_INACTIVE_JOINER, "Found inactive UserId"));
        }
        Ok(())
    }

    /// The inactive actor `user` can take back.
    /// A user id is whatever the game sends, so it alone doesn't give the actor back:
    /// the rejoin must come from the PeerParty player the actor joined as, when that is
    /// known (another player is told the user id isn't there, as Photon would).
    pub(super) fn validate_rejoin(
        &self,
        user: &str,
        player: Option<Player>,
    ) -> Result<i32, (i16, &'static str)> {
        if !self.created {
            return Err((err::GAME_DOES_NOT_EXIST, "Game does not exist"));
        }
        match self
            .actors
            .iter()
            .find(|a| !user.is_empty() && a.user_id == user)
        {
            Some(a) if a.player.is_some() && a.player != player => {
                Err((err::REJOINER_NOT_FOUND, "UserId not found"))
            }
            Some(a) if a.inactive_until.is_some() => Ok(a.nr),
            Some(_) => Err((err::FOUND_ACTIVE_JOINER, "Found active UserId")),
            None => Err((err::REJOINER_NOT_FOUND, "UserId not found")),
        }
    }

    pub(super) fn is_active(&self, nr: i32) -> bool {
        self.actor(nr).is_some_and(|a| a.inactive_until.is_none())
    }

    pub(super) fn has_active_actors(&self) -> bool {
        self.actors.iter().any(|a| a.inactive_until.is_none())
    }
}

/// Value equality for property matching: numbers compare by value whatever their
/// width (clients send MaxPlayers as byte or int).
pub(super) fn same(a: &Value, b: &Value) -> bool {
    let num = |v: &Value| {
        if matches!(v, Value::Bool(_)) {
            None
        } else {
            v.as_i64()
        }
    };
    match (num(a), num(b)) {
        (Some(x), Some(y)) => x == y,
        _ => a == b,
    }
}

#[derive(Default)]
pub(super) struct Lobby {
    pub(super) members: BTreeSet<u64>,
    pub(super) games: BTreeSet<String>,
}

pub(super) enum Receivers {
    Others,
    All,
    Master,
    Actors(Vec<i32>),
}
