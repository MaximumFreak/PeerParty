use super::super::value::{Table, table_weight};

// Operation codes (Luxon common_codes.hpp; the Photon Realtime client agrees).
pub mod op {
    pub const JOIN: u8 = 255;
    pub const LEAVE: u8 = 254;
    pub const RAISE_EVENT: u8 = 253;
    pub const SET_PROPERTIES: u8 = 252;
    pub const GET_PROPERTIES: u8 = 251;
    pub const CHANGE_GROUPS: u8 = 248;
    pub const AUTHENTICATE_ONCE: u8 = 231;
    pub const AUTHENTICATE: u8 = 230;
    pub const JOIN_LOBBY: u8 = 229;
    pub const LEAVE_LOBBY: u8 = 228;
    pub const CREATE_GAME: u8 = 227;
    pub const JOIN_GAME: u8 = 226;
    pub const JOIN_RANDOM_GAME: u8 = 225;
    pub const FIND_FRIENDS: u8 = 222;
    pub const LOBBY_STATS: u8 = 221;
    pub const GET_REGIONS: u8 = 220;
    pub const WEB_RPC: u8 = 219;
    pub const SETTINGS: u8 = 218;
    pub const GET_GAME_LIST: u8 = 217;
}

pub mod ev {
    pub const JOIN: u8 = 255;
    pub const LEAVE: u8 = 254;
    pub const PROPERTIES_CHANGED: u8 = 253;
    pub const GAME_LIST: u8 = 230;
    pub const GAME_LIST_UPDATE: u8 = 229;
    pub const APP_STATS: u8 = 226;
    pub const LOBBY_STATS: u8 = 224;
}

pub mod key {
    pub const GAME_ID: u8 = 255;
    pub const ACTOR_NR: u8 = 254;
    pub const TARGET_ACTOR: u8 = 253;
    pub const ACTOR_LIST: u8 = 252;
    pub const PROPERTIES: u8 = 251;
    pub const BROADCAST: u8 = 250;
    pub const PLAYER_PROPERTIES: u8 = 249;
    pub const GAME_PROPERTIES: u8 = 248;
    pub const CACHE: u8 = 247;
    pub const RECEIVER_GROUP: u8 = 246;
    pub const DATA: u8 = 245;
    /// An SQL lobby's filter (JoinRandomGame, GetGameList), in the same slot.
    pub const SQL_FILTER: u8 = 245;
    pub const CODE: u8 = 244;
    pub const CLEANUP_CACHE_ON_LEAVE: u8 = 241;
    pub const GROUP: u8 = 240;
    pub const REMOVE: u8 = 239;
    pub const PUBLISH_USER_ID: u8 = 239;
    pub const ADD: u8 = 238;
    pub const SUPPRESS_ROOM_EVENTS: u8 = 237;
    pub const EMPTY_ROOM_TTL: u8 = 236;
    pub const PLAYER_TTL: u8 = 235;
    pub const CHECK_USER_ON_JOIN: u8 = 232;
    pub const EXPECTED_VALUES: u8 = 231;
    pub const ADDRESS: u8 = 230;
    pub const PEER_COUNT: u8 = 229;
    pub const GAME_COUNT: u8 = 228;
    pub const MASTER_PEER_COUNT: u8 = 227;
    pub const USER_ID: u8 = 225;
    pub const APPLICATION_ID: u8 = 224;
    pub const POSITION: u8 = 223;
    pub const MATCHMAKING_TYPE: u8 = 223;
    pub const GAME_LIST: u8 = 222;
    pub const TOKEN: u8 = 221;
    pub const APP_VERSION: u8 = 220;
    pub const JOIN_MODE: u8 = 215;
    pub const LOBBY_NAME: u8 = 213;
    pub const LOBBY_TYPE: u8 = 212;
    pub const LOBBY_STATS: u8 = 211;
    pub const REGION: u8 = 210;
    pub const URI_PATH: u8 = 209;
    pub const WEB_RPC_PARAMETERS: u8 = 208;
    pub const WEB_RPC_RETURN_CODE: u8 = 207;
    pub const WEB_RPC_RETURN_MESSAGE: u8 = 206;
    pub const CACHE_SLICE_INDEX: u8 = 205;
    pub const PLUGINS: u8 = 204;
    pub const MASTER_CLIENT_ID: u8 = 203;
    pub const ENCRYPTION_DATA: u8 = 192;
    /// AuthOnce: encryption mode requested by the client (0 PayloadEncryption, 10
    /// DatagramEncryption, 11 DatagramEncryptionRandomSequence, 12/13 GCM).
    pub const ENCRYPTION_MODE: u8 = 193;
    /// AuthOnce: the protocol the client uses after the name server (0 UDP, 1 TCP,
    /// 4 WebSocket, 5 secure WebSocket).
    pub const EXPECTED_PROTOCOL: u8 = 195;
    pub const GAME_FLAGS: u8 = 191;
    /// Leave: the player will come back; Leave event: the actor is inactive.
    pub const IS_INACTIVE: u8 = 233;
}

pub mod err {
    pub const OK: i16 = 0;
    pub const OPERATION_INVALID: i16 = -2;
    pub const NOT_ALLOWED: i16 = -3;
    pub const INVALID_PARAMETERS: i16 = -6;
    pub const INVALID_AUTHENTICATION: i16 = 32767;
    pub const GAME_ID_ALREADY_EXISTS: i16 = 32766;
    pub const GAME_FULL: i16 = 32765;
    pub const GAME_CLOSED: i16 = 32764;
    pub const SERVER_FORBIDDEN: i16 = 32761;
    pub const NO_RANDOM_MATCH: i16 = 32760;
    pub const GAME_DOES_NOT_EXIST: i16 = 32758;
    pub const TOKEN_EXPIRED: i16 = 32753;
    pub const ALREADY_JOINED: i16 = 32750;
    pub const FOUND_INACTIVE_JOINER: i16 = 32749;
    pub const REJOINER_NOT_FOUND: i16 = 32748;
    pub const FOUND_ACTIVE_JOINER: i16 = 32746;
    pub const ACTOR_LIST_FULL: i16 = 32734;
}

pub mod prop {
    pub const MAX_PLAYERS: u8 = 255;
    pub const IS_VISIBLE: u8 = 254;
    pub const IS_OPEN: u8 = 253;
    pub const PLAYER_COUNT: u8 = 252;
    pub const REMOVED: u8 = 251;
    pub const LOBBY_PROPERTIES: u8 = 250;
    pub const MASTER_CLIENT_ID: u8 = 248;
    pub const PLAYER_TTL: u8 = 246;
    pub const EMPTY_ROOM_TTL: u8 = 245;
    pub const MAX_PLAYERS_INT: u8 = 243;
    pub const ACTOR_USER_ID: u8 = 253;
    /// Actor property: the player's name (NickName).
    pub const ACTOR_NAME: u8 = 255;
    /// Actor property: inactive (left with a PlayerTTL, may rejoin).
    pub const ACTOR_INACTIVE: u8 = 254;
}

/// JoinMode JoinOrRejoin: rejoin an inactive actor if one exists, else join normally.
pub(super) const JOIN_MODE_JOIN_OR_REJOIN: u8 = 2;
/// JoinMode Rejoin: take back this user's inactive actor.
pub(super) const JOIN_MODE_REJOIN: u8 = 3;

pub(super) const ENC_MODE_PAYLOAD: u8 = 0;
pub(super) const ENC_MODE_DATAGRAM: u8 = 10;
pub(super) const ENC_MODE_DATAGRAM_RANDOM_SEQ: u8 = 11;

pub mod flag {
    pub const CHECK_USER_ON_JOIN: u32 = 1;
    pub const DELETE_CACHE_ON_LEAVE: u32 = 2;
    pub const SUPPRESS_ROOM_EVENTS: u32 = 4;
    pub const PUBLISH_USER_ID: u32 = 8;
    pub const DELETE_NULL_PROPS: u32 = 16;
    pub const BROADCAST_PROPS_TO_ALL: u32 = 32;
    pub const SUPPRESS_PLAYER_INFO: u32 = 64;
}

/// The three servers, in socket order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Role {
    Name,
    Master,
    Game,
}

impl Role {
    pub const ALL: [Role; 3] = [Role::Name, Role::Master, Role::Game];

    pub fn label(self) -> &'static str {
        match self {
            Role::Name => "name server",
            Role::Master => "master server",
            Role::Game => "game server",
        }
    }
}

/// UDP ports: the defaults Photon clients use, and the "alternative" set
/// (`UseAlternativeUdpPorts`).
pub const PORTS: [[u16; 3]; 2] = [[5058, 5055, 5056], [27000, 27001, 27002]];

/// TCP ports (`ConnectionProtocol.Tcp`): the name server's is the one Photon clients
/// dial (4533); master and game servers are named in redirects. Their connections use
/// socket indexes `TCP_BASE..TCP_BASE + 3`.
pub const TCP_PORTS: [u16; 3] = [4533, 4530, 4531];
pub const TCP_BASE: usize = 6;

/// WebSocket ports (`ConnectionProtocol.WebSocket`), as Photon Cloud's: name server
/// 9093 (and 80, where older Realtime clients dial it), master 9090, game 9091. Their
/// connections use socket indexes `WS_BASE..WS_BASE + 3` (plain `ws://`) and
/// `WSS_BASE..WSS_BASE + 3` (`wss://` terminated by wss.rs).
pub const WS_PORTS: [u16; 3] = [9093, 9090, 9091];
pub const WS_NAME_PORT_OLD: u16 = 80;
pub const WS_BASE: usize = 9;
pub const WSS_BASE: usize = 12;

/// Direct Photon Chat FrontEnd ports (for clients with `UseNameServer = false`).
pub const CHAT_UDP_PORT: u16 = 5057;
pub const CHAT_TCP_PORT: u16 = 4532;
pub const CHAT_WS_PORT: u16 = 9092;
pub const CHAT_WSS_PORT: u16 = 19092;

/// RFC 5389 STUN Binding responder port for Fusion.
pub const STUN_UDP_PORT: u16 = 3478;

/// Whether a socket index is a WebSocket one (plain `ws://` or `wss://`).
pub fn is_ws(index: usize) -> bool {
    index >= WS_BASE
}

/// Whether a socket index is a secure WebSocket (`wss://`) one.
pub fn is_wss(index: usize) -> bool {
    index >= WSS_BASE
}

pub fn socket_index(role: Role, alt: bool) -> usize {
    Role::ALL.iter().position(|r| *r == role).unwrap_or(0) + if alt { 3 } else { 0 }
}

pub fn socket_role(index: usize) -> (Role, bool) {
    let role = Role::ALL.get(index % 3).copied().unwrap_or(Role::Name);
    (role, (3..TCP_BASE).contains(&index))
}

/// Whether a socket index is a TCP one.
pub fn is_tcp(index: usize) -> bool {
    index >= TCP_BASE
}

/// Region pings are 13 bytes, twelve 0x7D and a sequence byte, to be echoed back
/// unchanged (the client's PingMono; photon-server answers the same way).
pub fn is_region_ping(data: &[u8]) -> bool {
    data.len() == 13
        && data
            .get(..12)
            .is_some_and(|prefix| prefix.iter().all(|b| *b == 0x7D))
}

/// What the client gets in GetRegions: the usual Photon Cloud region codes, all
/// pointing at this server, so games with a region whitelist still find one.
pub(super) const REGIONS: [&str; 14] = [
    "eu", "us", "usw", "asia", "jp", "au", "sa", "cae", "kr", "in", "za", "uae", "tr", "hk",
];

pub(super) const TOKEN_GRACE: i64 = 30_000;
pub(super) const PENDING_GAME_TTL: i64 = 30_000;
pub(super) const LIST_UPDATE_EVERY: i64 = 1_000;
pub(super) const APP_STATS_EVERY: i64 = 5_000;
pub(super) const MAX_LIST: usize = 500;
/// Limits on what clients may have the server keep. Connections: each datagram is an
/// O(connections) pass, and one that never finishes its handshake stays ten seconds.
/// A room's cached events (every joiner is sent them all), and the properties of a
/// room or of an actor: Photon Cloud's own limit for a room's is 500 KiB.
pub(super) const MAX_CONNS: usize = 1024;
pub(super) const CACHE_EVENTS: usize = 4096;
pub(super) const CACHE_BYTES: usize = 8 << 20;
pub(super) const PROPS_KEYS: usize = 2048;
pub(super) const PROPS_BYTES: usize = 1 << 20;
/// Photon Cloud's longest EmptyRoomTtl; a room nobody is in isn't kept for days.
pub(super) const EMPTY_ROOM_TTL_MAX: i32 = 300_000;

/// Whether an update is small enough to merge at all (each of its keys is looked for
/// among the ones there).
pub(super) fn update_fits(update: &Table) -> bool {
    update.len() <= PROPS_KEYS * 2
}

/// Whether properties, after an update, are within what is kept.
pub(super) fn props_fit(now: &Table) -> bool {
    now.len() <= PROPS_KEYS && table_weight(now) <= PROPS_BYTES
}

#[cfg(test)]
mod tests {
    use super::super::super::value::Value;
    use super::*;

    #[test]
    fn role_labels_and_socket_index_round_trip() {
        assert_eq!(Role::Name.label(), "name server");
        assert_eq!(Role::Master.label(), "master server");
        assert_eq!(Role::Game.label(), "game server");

        for (i, &role) in Role::ALL.iter().enumerate() {
            assert_eq!(socket_index(role, false), i);
            assert_eq!(socket_role(i), (role, false));
            assert!(!is_tcp(i));
            assert!(!is_ws(i));

            let alt = socket_index(role, true);
            assert_eq!(alt, i + 3);
            assert_eq!(socket_role(alt), (role, true));
            assert!(!is_tcp(alt));
            assert!(!is_ws(alt));

            let tcp = TCP_BASE + i;
            assert_eq!(socket_role(tcp), (role, false));
            assert!(is_tcp(tcp));
            assert!(!is_ws(tcp));

            let ws = WS_BASE + i;
            assert_eq!(socket_role(ws), (role, false));
            assert!(is_tcp(ws));
            assert!(is_ws(ws));
            assert!(!is_wss(ws));

            let wss = WSS_BASE + i;
            assert_eq!(socket_role(wss), (role, false));
            assert!(is_tcp(wss));
            assert!(is_ws(wss));
            assert!(is_wss(wss));
        }
    }

    #[test]
    fn region_ping_detection() {
        let mut ping = [0x7Du8; 13];
        ping[12] = 0x05;
        assert!(is_region_ping(&ping));
        assert!(!is_region_ping(&ping[..12]));
        let mut too_long = ping.to_vec();
        too_long.push(0);
        assert!(!is_region_ping(&too_long));
        ping[3] = 0x7C;
        assert!(!is_region_ping(&ping));
    }

    #[test]
    fn update_fits_and_props_fit_enforce_limits() {
        let small: Table = (0..10).map(|i| (Value::Int(i), Value::Byte(1))).collect();
        assert!(update_fits(&small));
        assert!(props_fit(&small));

        let at_update_limit: Table = (0..(PROPS_KEYS * 2) as i32)
            .map(|i| (Value::Int(i), Value::Null))
            .collect();
        assert!(update_fits(&at_update_limit));
        let mut over_update_limit = at_update_limit;
        over_update_limit.push((Value::Int(-1), Value::Null));
        assert!(!update_fits(&over_update_limit));

        let at_props_limit: Table = (0..PROPS_KEYS as i32)
            .map(|i| (Value::Int(i), Value::Null))
            .collect();
        assert!(props_fit(&at_props_limit));
        let mut over_props_limit = at_props_limit;
        over_props_limit.push((Value::Int(-1), Value::Null));
        assert!(!props_fit(&over_props_limit));

        let huge_val = vec![(
            Value::Str("big".into()),
            Value::Bytes(vec![0u8; PROPS_BYTES + 1]),
        )];
        assert!(!props_fit(&huge_val));
    }
}
