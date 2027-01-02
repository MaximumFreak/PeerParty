use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::{IpAddr, SocketAddr};

use super::super::enet::Peer;
use super::super::message::Proto;
use super::super::value::*;
use super::{
    EMPTY_ROOM_TTL_MAX, MAX_CONNS, PENDING_GAME_TTL, Player, Role, err, flag, is_custom, prop,
    socket_role,
};
use crate::util::crypto::Aes;

pub(super) type AppKey = (String, String);
pub(super) type LobbyKey = (AppKey, String, u8);
pub(super) type GameKey = (AppKey, String);

#[derive(Clone, Copy)]
pub(super) enum Encryption {
    Payload([u8; 32]),
    Datagram {
        enc: [u8; 32],
        hmac: [u8; 32],
        random_seq: bool,
    },
}

pub(super) struct Persist {
    pub(super) app: AppKey,
    pub(super) user_id: String,
    pub(super) encryption: Option<Encryption>,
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
    pub(super) aes: Option<Aes>,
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
        g == 0
            || self
                .groups
                .get((g / 64) as usize)
                .is_some_and(|word| word & (1 << (g % 64)) != 0)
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
    pub(super) slice: i32,
    pub(super) group: u8,
}

pub(super) struct Game {
    pub(super) lobby: LobbyKey,
    pub(super) created: bool,
    pub(super) open: bool,
    pub(super) visible: bool,
    pub(super) max_players: i32,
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
    pub(super) cache_slice: i32,
    pub(super) keep_until: i64,
    /// Rooms that asked for Photon's Fusion plugin get PeerParty's (fusion.rs).
    pub(super) fusion: Option<super::super::fusion::Plugin>,
    /// Rooms using Photon Quantum's deterministic plugin get PeerParty's (quantum.rs).
    pub(super) quantum: Option<super::super::quantum::Plugin>,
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
            cache_slice: 0,
            keep_until: now + PENDING_GAME_TTL,
            fusion: None,
            quantum: None,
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
        let mut t = Vec::with_capacity(self.custom.len() + 9);
        t.extend_from_slice(&self.custom);
        table_set(
            &mut t,
            Value::Byte(prop::MAX_PLAYERS),
            Value::Byte(self.max_players.clamp(0, 255) as u8),
        );
        table_set(
            &mut t,
            Value::Byte(prop::MAX_PLAYERS_INT),
            Value::Int(self.max_players),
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

    /// Luxon `Game::get_lobby_game_props`, plus 243 (int MaxPlayers).
    pub(super) fn lobby_view(&self) -> Table {
        let mut t = vec![
            (Value::Byte(prop::PLAYER_COUNT), Value::Byte(self.count())),
            (Value::Byte(prop::IS_OPEN), Value::Bool(self.open)),
            (
                Value::Byte(prop::MAX_PLAYERS),
                Value::Byte(self.max_players.clamp(0, 255) as u8),
            ),
            (
                Value::Byte(prop::MAX_PLAYERS_INT),
                Value::Int(self.max_players),
            ),
        ];
        for k in &self.lobby_props {
            if let Some((_, v)) = self
                .custom
                .iter()
                .find(|(ck, _)| matches!(ck, Value::Str(s) if s == k))
            {
                t.push((Value::Str(k.clone()), v.clone()));
            }
        }
        t
    }

    pub(super) fn prop(&self, k: &Value) -> Option<Value> {
        if let Value::Byte(b) = k {
            let v = match *b {
                prop::MAX_PLAYERS => Value::Byte(self.max_players.clamp(0, 255) as u8),
                prop::MAX_PLAYERS_INT => Value::Int(self.max_players),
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

    /// A lobby property by name, for SQL filters.
    pub(super) fn sql_prop(&self, name: &str) -> Option<Value> {
        self.custom
            .iter()
            .find(|(k, _)| matches!(k, Value::Str(s) if s.eq_ignore_ascii_case(name)))
            .map(|(_, v)| v.clone())
    }

    /// Luxon `Game::expect_game_props`: every expected value must match (a missing
    /// property matches null).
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
        let has_max_int = table_get(update, &Value::Byte(prop::MAX_PLAYERS_INT))
            .and_then(Value::as_i64)
            .is_some();
        let (mut list, mut hidden) = (false, false);
        for (k, v) in update {
            match (k, v) {
                // A byte from older clients; Photon Realtime 4.1.6+ (`RoomOptions.MaxPlayers`
                // is an int there; Fusion 1.1's) sends an int or `MAX_PLAYERS_INT` (243).
                (Value::Byte(prop::MAX_PLAYERS), v) if !has_max_int => {
                    if let Some(n) = v.as_i64() {
                        let n = n.clamp(0, 255) as i32;
                        list |= self.max_players != n;
                        self.max_players = n;
                    }
                }
                (Value::Byte(prop::MAX_PLAYERS_INT), v) => {
                    if let Some(n) = v.as_i64() {
                        let n = n.clamp(0, i32::MAX as i64) as i32;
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
                    if let Some(n) = v.as_i32()
                        && self.actor(n).is_some()
                    {
                        self.master = n;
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
        if self.actors.len() + 1 > MAX_CONNS {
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
                .any(|a| a.user_id == user && a.ip == ip && a.inactive_until.is_some())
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn sample_game(now: i64) -> Game {
        let lobby = (("app".into(), "1.0".into()), String::new(), 0);
        Game::new(lobby, now)
    }

    fn sample_actor(nr: i32, user: &str, ip: IpAddr) -> Actor {
        Actor {
            conn: nr as u64,
            nr,
            props: Vec::new(),
            groups: [0; 4],
            user_id: user.into(),
            ip,
            player: None,
            inactive_until: None,
        }
    }

    #[test]
    fn same_compares_numeric_widths_but_not_bools() {
        assert!(same(&Value::Byte(4), &Value::Int(4)));
        assert!(same(&Value::Short(4), &Value::Long(4)));
        assert!(!same(&Value::Bool(true), &Value::Byte(1)));
        assert!(!same(&Value::Bool(false), &Value::Int(0)));
        assert!(same(&Value::Bool(true), &Value::Bool(true)));
        assert!(same(&Value::Null, &Value::Null));
        assert!(same(&Value::Str("a".into()), &Value::Str("a".into())));
        assert!(!same(&Value::Str("a".into()), &Value::Str("b".into())));
    }

    #[test]
    fn actor_group_bitmask_across_all_words() {
        let mut a = sample_actor(1, "u1", IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert!(a.in_group(0));
        assert!(!a.in_group(1));
        assert!(!a.in_group(255));

        for g in [1u8, 63, 64, 128, 192, 255] {
            a.groups[(g / 64) as usize] |= 1u64 << (g % 64);
            assert!(a.in_group(g), "group {g} should be set");
        }
        assert!(!a.in_group(2));
        assert!(!a.in_group(65));
        assert!(!a.in_group(254));
    }

    #[test]
    fn game_props_lobby_view_and_sql_prop() {
        let mut g = sample_game(1000);
        g.max_players = 4;
        g.lobby_props = vec!["map".into(), "C0".into()];
        g.custom = vec![
            (Value::Str("map".into()), Value::Str("arena".into())),
            (Value::Str("secret".into()), Value::Int(99)),
            (Value::Str("C0".into()), Value::Int(7)),
            (Value::Byte(prop::MAX_PLAYERS_INT), Value::Int(4)),
        ];

        let all = g.props();
        assert_eq!(
            table_get(&all, &Value::Byte(prop::MAX_PLAYERS)),
            Some(&Value::Byte(4))
        );
        assert_eq!(
            table_get(&all, &Value::Str("secret".into())),
            Some(&Value::Int(99))
        );

        let view = g.lobby_view();
        assert_eq!(
            table_get(&view, &Value::Str("map".into())),
            Some(&Value::Str("arena".into()))
        );
        assert_eq!(
            table_get(&view, &Value::Byte(prop::MAX_PLAYERS_INT)),
            Some(&Value::Int(4))
        );
        assert_eq!(table_get(&view, &Value::Str("secret".into())), None);

        assert_eq!(g.sql_prop("c0"), Some(Value::Int(7)));
        assert_eq!(g.sql_prop("MAP"), Some(Value::Str("arena".into())));
        assert_eq!(g.sql_prop("missing"), None);
    }

    #[test]
    fn game_matches_expected_values_and_null_for_missing() {
        let mut g = sample_game(1000);
        g.max_players = 8;
        g.custom = vec![(Value::Str("mode".into()), Value::Str("coop".into()))];

        assert!(g.matches(&vec![
            (Value::Byte(prop::MAX_PLAYERS), Value::Int(8)),
            (Value::Str("mode".into()), Value::Str("coop".into())),
            (Value::Str("absent".into()), Value::Null),
        ]));
        assert!(!g.matches(&vec![(Value::Str("mode".into()), Value::Str("pvp".into()))]));
        assert!(!g.matches(&vec![(Value::Str("absent".into()), Value::Int(1))]));
    }

    #[test]
    fn game_apply_updates_builtin_and_custom_props() {
        let mut g = sample_game(1000);
        g.actors
            .push(sample_actor(2, "u2", IpAddr::V4(Ipv4Addr::LOCALHOST)));
        g.lobby_props = vec!["map".into()];

        let (list, hidden) = g.apply(&vec![
            (Value::Byte(prop::MAX_PLAYERS), Value::Int(300)),
            (Value::Byte(prop::IS_VISIBLE), Value::Bool(false)),
            (Value::Byte(prop::IS_OPEN), Value::Bool(false)),
            (Value::Byte(prop::PLAYER_TTL), Value::Int(15_000)),
            (Value::Byte(prop::EMPTY_ROOM_TTL), Value::Int(999_999)),
            (Value::Byte(prop::MASTER_CLIENT_ID), Value::Int(99)),
            (Value::Str("map".into()), Value::Str("forest".into())),
        ]);
        assert!(list);
        assert!(hidden);
        assert_eq!(g.max_players, 255);
        assert!(!g.visible);
        assert!(!g.open);
        assert_eq!(g.player_ttl, 15_000);
        assert_eq!(g.empty_ttl, EMPTY_ROOM_TTL_MAX);
        // Actor 99 does not exist, so master stays 1.
        assert_eq!(g.master, 1);

        // Existing actor 2 can become master, and making visible again flags list.
        let (list2, hidden2) = g.apply(&vec![
            (Value::Byte(prop::MASTER_CLIENT_ID), Value::Int(2)),
            (Value::Byte(prop::IS_VISIBLE), Value::Bool(true)),
        ]);
        assert!(list2);
        assert!(!hidden2);
        assert_eq!(g.master, 2);
        assert!(g.visible);
    }

    #[test]
    fn game_custom_after_and_apply_delete_null_props_flag() {
        let mut g = sample_game(1000);
        g.custom = vec![
            (Value::Str("a".into()), Value::Int(1)),
            (Value::Str("b".into()), Value::Int(2)),
        ];
        let upd = vec![
            (Value::Str("a".into()), Value::Null),
            (Value::Byte(prop::IS_OPEN), Value::Bool(false)),
        ];

        // Without DELETE_NULL_PROPS, Null is stored as a value.
        let preview = g.custom_after(&upd);
        assert_eq!(
            table_get(&preview, &Value::Str("a".into())),
            Some(&Value::Null)
        );
        assert_eq!(
            table_get(&g.custom, &Value::Str("a".into())),
            Some(&Value::Int(1))
        );

        // With DELETE_NULL_PROPS, Null removes the key.
        g.flags |= flag::DELETE_NULL_PROPS;
        let preview_del = g.custom_after(&upd);
        assert_eq!(table_get(&preview_del, &Value::Str("a".into())), None);
        g.apply(&upd);
        assert_eq!(table_get(&g.custom, &Value::Str("a".into())), None);
        assert_eq!(
            table_get(&g.custom, &Value::Str("b".into())),
            Some(&Value::Int(2))
        );
    }

    #[test]
    fn validate_join_enforces_state_capacity_reservations_and_duplicates() {
        let ip1 = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
        let ip2 = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2));
        let mut g = sample_game(1000);

        assert_eq!(
            g.validate_join("u1", ip1, 1000).unwrap_err().0,
            err::GAME_DOES_NOT_EXIST
        );
        g.created = true;
        g.open = false;
        assert_eq!(
            g.validate_join("u1", ip1, 1000).unwrap_err().0,
            err::GAME_CLOSED
        );
        g.open = true;
        g.max_players = 2;
        g.actors.push(sample_actor(1, "u1", ip1));

        // Same user from same IP blocked by CHECK_USER_ON_JOIN; different IP allowed.
        assert_eq!(
            g.validate_join("u1", ip1, 1000).unwrap_err().0,
            err::ALREADY_JOINED
        );
        assert!(g.validate_join("u1", ip2, 1000).is_ok());

        // Active reservation for "u3" fills the last slot for "u2", but not for "u3".
        g.expected.insert("u3".into(), 2000);
        assert_eq!(
            g.validate_join("u2", ip2, 1500).unwrap_err().0,
            err::GAME_FULL
        );
        assert!(g.validate_join("u3", ip2, 1500).is_ok());
        // Once reservation expires, "u2" can join.
        assert!(g.validate_join("u2", ip2, 2500).is_ok());

        // Inactive user from same IP cannot normal-join (must rejoin),
        // but a different LAN IP with the same UserId is allowed.
        let mut inactive = sample_actor(2, "u_away", ip2);
        inactive.inactive_until = Some(5000);
        g.max_players = 4;
        g.actors.push(inactive);
        assert_eq!(
            g.validate_join("u_away", ip2, 2500).unwrap_err().0,
            err::FOUND_INACTIVE_JOINER
        );
        assert!(g.validate_join("u_away", ip1, 2500).is_ok());

        // MAX_PLAYERS_INT > 255 syncs with props() and lobby_view() and clamps byte 255.
        let (list, _) = g.apply(&vec![
            (Value::Byte(prop::MAX_PLAYERS), Value::Byte(0)),
            (Value::Byte(prop::MAX_PLAYERS_INT), Value::Int(500)),
        ]);
        assert!(list);
        assert_eq!(g.max_players, 500);
        let p = g.props();
        assert_eq!(
            table_get(&p, &Value::Byte(prop::MAX_PLAYERS)),
            Some(&Value::Byte(255))
        );
        assert_eq!(
            table_get(&p, &Value::Byte(prop::MAX_PLAYERS_INT)),
            Some(&Value::Int(500))
        );
        let view = g.lobby_view();
        assert_eq!(
            table_get(&view, &Value::Byte(prop::MAX_PLAYERS_INT)),
            Some(&Value::Int(500))
        );
    }

    #[test]
    fn validate_rejoin_checks_created_player_active_and_inactive() {
        let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let mut g = sample_game(1000);
        assert_eq!(
            g.validate_rejoin("u1", None).unwrap_err().0,
            err::GAME_DOES_NOT_EXIST
        );
        g.created = true;

        let active = sample_actor(1, "active", ip);
        let mut inactive = sample_actor(2, "away", ip);
        inactive.inactive_until = Some(5000);
        inactive.player = Some([1u8; 16]);
        g.actors.push(active);
        g.actors.push(inactive);

        assert!(g.is_active(1));
        assert!(!g.is_active(2));
        assert!(g.has_active_actors());

        assert_eq!(g.validate_rejoin("away", Some([1u8; 16])), Ok(2));
        assert_eq!(
            g.validate_rejoin("away", Some([2u8; 16])).unwrap_err().0,
            err::REJOINER_NOT_FOUND
        );
        assert_eq!(
            g.validate_rejoin("active", None).unwrap_err().0,
            err::FOUND_ACTIVE_JOINER
        );
        assert_eq!(
            g.validate_rejoin("", None).unwrap_err().0,
            err::REJOINER_NOT_FOUND
        );
        assert_eq!(
            g.validate_rejoin("nobody", None).unwrap_err().0,
            err::REJOINER_NOT_FOUND
        );
    }
}
