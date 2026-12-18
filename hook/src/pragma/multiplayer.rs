//! Pragma Engine `PartyRpc.*`, `MatchmakingRpc.*`, and `GameInstanceRpc.*`
//! backed by PeerParty LAN lobbies (`pragma.party`, `pragma.game`) and P2P
//! invite packets (`pragma:invite`).

use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;
use std::time::Duration;

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Attr, Lobby, PeerId, Permission, Query, Value};

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::encoding::{random_text, uuid};
use crate::util::json::Json;

use super::auth::{
    DEFAULT_GAME_SHARD_ID, discriminator_of, local_identity, peer_from_pragma_id, player_id_of,
    resolve_display_name, response_type_for, rpc_error, rpc_response,
};
use super::{GAME_NS, INVITE_SOCK, PARTY_NS, ws};

const INVITE_CODE_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const INVITE_CODE_LEN: usize = 6;
const DEFAULT_GAME_PORT: u16 = 7777;
const MAX_PARTIES: usize = 64;
const MAX_GAMES: usize = 64;
const MAX_INVITES: usize = 64;
const MAX_EXT_LEN: usize = 8192;
const MAX_ZONES: usize = 16;
const SEARCH_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Clone, Debug)]
struct PartyPlayerRec {
    player_id: String,
    social_id: String,
    display_name: String,
    discriminator: String,
    is_leader: bool,
    is_ready: bool,
    team_number: i32,
    ext: String,
    zone_pings: BTreeMap<String, i32>,
}

impl PartyPlayerRec {
    fn to_json(&self) -> Json {
        let ext = Json::parse(&self.ext).unwrap_or_else(|| Json::obj(vec![]));
        let pings: Vec<(String, Json)> = self
            .zone_pings
            .iter()
            .map(|(z, ms)| (z.clone(), Json::int(i64::from(*ms))))
            .collect();
        Json::obj(vec![
            ("playerId", Json::str(&self.player_id)),
            ("socialId", Json::str(&self.social_id)),
            (
                "displayName",
                Json::obj(vec![
                    ("displayName", Json::str(&self.display_name)),
                    ("discriminator", Json::str(&self.discriminator)),
                ]),
            ),
            ("isLeader", Json::Bool(self.is_leader)),
            ("isReady", Json::Bool(self.is_ready)),
            ("teamNumber", Json::int(i64::from(self.team_number))),
            ("ext", ext),
            ("gameServerZoneToPing", Json::Obj(pings)),
        ])
    }

    fn from_json(j: &Json) -> Option<Self> {
        let player_id = j.get_str("playerId")?.to_string();
        let social_id = j.get_str("socialId").unwrap_or(&player_id).to_string();
        let display_name = j
            .get("displayName")
            .get_str("displayName")
            .unwrap_or("Player")
            .to_string();
        let discriminator = j
            .get("displayName")
            .get_str("discriminator")
            .unwrap_or("0001")
            .to_string();
        let is_leader = j.get_bool("isLeader").unwrap_or(false);
        let is_ready = j.get_bool("isReady").unwrap_or(false);
        let team_number = j.get_i32("teamNumber").unwrap_or(0);
        let ext = clamp_str(&j.get("ext").to_string(), MAX_EXT_LEN);
        let mut zone_pings = BTreeMap::new();
        for (z, v) in j.get("gameServerZoneToPing").as_obj() {
            if zone_pings.len() < MAX_ZONES {
                zone_pings.insert(z.clone(), v.as_i64().unwrap_or(1) as i32);
            }
        }
        Some(Self {
            player_id,
            social_id,
            display_name,
            discriminator,
            is_leader,
            is_ready,
            team_number,
            ext,
            zone_pings,
        })
    }
}

#[derive(Clone, Debug)]
struct PartyRec {
    party_id: String,
    lan_id: Option<String>,
    invite_code: String,
    version: i64,
    ext: String,
    preferred_zones: Vec<String>,
    in_matchmaking: bool,
    players: Vec<PartyPlayerRec>,
}

impl PartyRec {
    fn to_json(&self) -> Json {
        let ext = Json::parse(&self.ext).unwrap_or_else(|| Json::obj(vec![]));
        let players: Vec<Json> = self.players.iter().map(PartyPlayerRec::to_json).collect();
        let zones: Vec<Json> = self.preferred_zones.iter().map(Json::str).collect();
        Json::obj(vec![
            ("partyId", Json::str(&self.party_id)),
            ("inviteCode", Json::str(&self.invite_code)),
            ("version", Json::int(self.version)),
            ("ext", ext),
            ("preferredGameServerZones", Json::Arr(zones)),
            ("inMatchmaking", Json::Bool(self.in_matchmaking)),
            ("players", Json::Arr(players)),
        ])
    }

    fn from_lan_lobby(l: &Lobby) -> Option<Self> {
        let party_id = attr_str(l, "pragma_party_id")?;
        let invite_code = attr_str(l, "pragma_invite_code").unwrap_or_default();
        let version = attr_str(l, "pragma_version")
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(1);
        let ext = attr_str(l, "pragma_ext").unwrap_or_else(|| "{}".to_string());
        let preferred_zones = attr_str(l, "pragma_zones")
            .and_then(|s| Json::parse(&s))
            .map(|arr| {
                arr.as_arr()
                    .iter()
                    .filter_map(|v| v.as_str().map(|z| clamp_str(z, 64)))
                    .filter(|z| !z.is_empty())
                    .take(MAX_ZONES)
                    .collect::<Vec<String>>()
            })
            .filter(|z| !z.is_empty())
            .unwrap_or_else(|| vec!["local-lan".to_string()]);
        let in_matchmaking =
            attr_str(l, "pragma_in_matchmaking").is_some_and(|v| v.eq_ignore_ascii_case("true"));
        let mut players = Vec::new();
        if let Some(pj) = attr_str(l, "pragma_players")
            && let Some(arr) = Json::parse(&pj)
        {
            for item in arr.as_arr() {
                if let Some(p) = PartyPlayerRec::from_json(item) {
                    players.push(p);
                }
            }
        }
        if !l.members.is_empty() {
            let live_ids: Vec<String> = l.members.iter().map(|m| player_id_of(m.id)).collect();
            players.retain(|p| live_ids.contains(&p.player_id));
            for m in &l.members {
                let pid = player_id_of(m.id);
                if !players.iter().any(|p| p.player_id == pid) {
                    let disc = discriminator_of(m.id);
                    let fallback = format!("Player{disc}");
                    let (name, _) = resolve_display_name(&pid, &fallback, &disc);
                    players.push(PartyPlayerRec {
                        player_id: pid.clone(),
                        social_id: pid,
                        display_name: name,
                        discriminator: disc,
                        is_leader: players.is_empty(),
                        is_ready: true,
                        team_number: 0,
                        ext: "{}".to_string(),
                        zone_pings: BTreeMap::new(),
                    });
                }
            }
            if !players.iter().any(|p| p.is_leader)
                && let Some(first) = players.first_mut()
            {
                first.is_leader = true;
            }
        }
        Some(Self {
            party_id,
            lan_id: Some(l.id.clone()),
            invite_code,
            version,
            ext,
            preferred_zones,
            in_matchmaking,
            players,
        })
    }
}

#[derive(Clone, Debug)]
struct InviteRec {
    invite_id: String,
    party_id: String,
    invite_code: String,
    inviter_id: String,
    invitee_id: String,
}

impl InviteRec {
    fn to_json(&self) -> Json {
        Json::obj(vec![
            ("inviteId", Json::str(&self.invite_id)),
            ("partyId", Json::str(&self.party_id)),
            ("inviteCode", Json::str(&self.invite_code)),
            ("inviterId", Json::str(&self.inviter_id)),
            ("inviteeId", Json::str(&self.invitee_id)),
        ])
    }
}

#[derive(Clone, Debug)]
struct GameInstanceRec {
    game_instance_id: String,
    lan_id: Option<String>,
    host_player_id: String,
    host_ip: String,
    host_port: u16,
    version: i64,
    ext: String,
    players: Vec<String>,
    linked: bool,
}

impl GameInstanceRec {
    fn host_connection_details_json(&self) -> Json {
        let token = format!(
            "pp-pragma-gi-{}",
            random_text(20, b"abcdefghijklmnopqrstuvwxyz0123456789")
        );
        Json::obj(vec![
            ("gameInstanceId", Json::str(&self.game_instance_id)),
            ("hostName", Json::str(&self.host_ip)),
            ("hostIp", Json::str(&self.host_ip)),
            ("port", Json::int(i64::from(self.host_port))),
            ("connectionToken", Json::str(token)),
            ("gameServerZone", Json::str("local-lan")),
            ("ext", Json::obj(vec![])),
        ])
    }

    fn to_json(&self) -> Json {
        let ext = Json::parse(&self.ext).unwrap_or_else(|| Json::obj(vec![]));
        let players: Vec<Json> = self
            .players
            .iter()
            .map(|pid| {
                let (name, disc) = resolve_display_name(pid, "Player", "0001");
                Json::obj(vec![
                    ("playerId", Json::str(pid)),
                    ("socialId", Json::str(pid)),
                    (
                        "displayName",
                        Json::obj(vec![
                            ("displayName", Json::str(name)),
                            ("discriminator", Json::str(disc)),
                        ]),
                    ),
                    ("teamNumber", Json::int(0)),
                    ("ext", Json::obj(vec![])),
                ])
            })
            .collect();
        Json::obj(vec![
            ("gameInstanceId", Json::str(&self.game_instance_id)),
            ("gameShardId", Json::str(DEFAULT_GAME_SHARD_ID)),
            ("version", Json::int(self.version)),
            ("hostPlayerId", Json::str(&self.host_player_id)),
            ("hostConnectionDetails", self.host_connection_details_json()),
            ("ext", ext),
            ("players", Json::Arr(players)),
        ])
    }

    fn from_lan_lobby(l: &Lobby) -> Option<Self> {
        let game_instance_id = attr_str(l, "pragma_game_id")?;
        let host_player_id = attr_str(l, "pragma_host_player").unwrap_or_default();
        let host_ip = attr_str(l, "pragma_host_ip").unwrap_or_else(|| "127.0.0.1".to_string());
        let host_port = attr_str(l, "pragma_host_port")
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(DEFAULT_GAME_PORT);
        let ext = attr_str(l, "pragma_ext").unwrap_or_else(|| "{}".to_string());
        let mut players: Vec<String> = l.members.iter().map(|m| player_id_of(m.id)).collect();
        if !host_player_id.is_empty() && !players.contains(&host_player_id) {
            players.push(host_player_id.clone());
        }
        Some(Self {
            game_instance_id,
            lan_id: Some(l.id.clone()),
            host_player_id,
            host_ip,
            host_port,
            version: 1,
            ext,
            players,
            linked: true,
        })
    }
}

#[derive(Default)]
struct MpState {
    parties: HashMap<String, PartyRec>,
    current_party_id: Option<String>,
    invites: HashMap<String, InviteRec>,
    games: HashMap<String, GameInstanceRec>,
    current_game_id: Option<String>,
    matchmaking_id: Option<String>,
}

fn state() -> &'static Mutex<MpState> {
    static STATE: OnceLock<Mutex<MpState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("pragma.multiplayer", MpState::default()))
}

fn clamp_str(s: &str, max: usize) -> String {
    s.trim().chars().take(max).collect()
}

fn pub_attr(key: &str, value: &str) -> Attr {
    Attr {
        key: key.to_string(),
        value: Value::Str(value.to_string()),
        public: true,
    }
}

fn attr_str(l: &Lobby, key: &str) -> Option<String> {
    l.attrs
        .iter()
        .find(|a| a.key == key)
        .map(|a| match &a.value {
            Value::Str(s) => s.clone(),
            Value::Int(n) => n.to_string(),
            Value::Double(d) => d.to_string(),
            Value::Bool(b) => b.to_string(),
        })
}

/// Resolves the best reachable IPv4 address for the elected host peer on PeerParty's LAN.
pub fn resolve_host_ip(host_peer: Option<PeerId>) -> String {
    if let Some(peer) = host_peer {
        if let Some(ip) = crate::net::vlan::vlan_ip_for_peer(peer) {
            return ip.to_string();
        }
        if let Some(lan) = crate::net::lan_if_started()
            && lan.me() == peer
            && let Some(own_ip) = crate::net::vlan::own_virtual_ip()
        {
            return own_ip.to_string();
        }
    }
    if let Some(own_ip) = crate::net::vlan::own_virtual_ip() {
        return own_ip.to_string();
    }
    "127.0.0.1".to_string()
}

fn publish_party_to_lan(rec: &mut PartyRec) {
    let Some(lan) = crate::net::lan_if_started() else {
        return;
    };
    let players_json =
        Json::Arr(rec.players.iter().map(PartyPlayerRec::to_json).collect()).to_string();
    let zones_json = Json::Arr(rec.preferred_zones.iter().map(Json::str).collect()).to_string();
    let mut lob = Lobby::new(PARTY_NS);
    lob.id = rec.party_id.clone();
    lob.max_members = 16;
    lob.permission = Permission::Public;
    lob.attrs = vec![
        pub_attr("pragma_party_id", &rec.party_id),
        pub_attr("pragma_invite_code", &rec.invite_code),
        pub_attr("pragma_version", &rec.version.to_string()),
        pub_attr("pragma_ext", &rec.ext),
        pub_attr("pragma_players", &players_json),
        pub_attr("pragma_zones", &zones_json),
        pub_attr(
            "pragma_in_matchmaking",
            if rec.in_matchmaking { "true" } else { "false" },
        ),
    ];
    if let Some(lan_id) = rec.lan_id.as_deref() {
        if lan.is_owner(lan_id) {
            let _ = lan.update(lan_id, Some(&lob), &[], &[]);
        }
    } else if let Ok(created) = lan.create_lobby(lob) {
        rec.lan_id = Some(created.id);
    }
}

fn sync_party_to_lan(rec: &mut PartyRec) {
    let had_lan = rec.lan_id.is_some();
    publish_party_to_lan(rec);
    if !had_lan && let Some(lan_id) = rec.lan_id.clone() {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
        if let Some(existing) = st.parties.get_mut(&rec.party_id) {
            existing.lan_id = Some(lan_id);
        }
    }
}

fn publish_game_to_lan(rec: &mut GameInstanceRec) {
    let Some(lan) = crate::net::lan_if_started() else {
        return;
    };
    let mut lob = Lobby::new(GAME_NS);
    lob.id = rec.game_instance_id.clone();
    lob.max_members = 32;
    lob.permission = Permission::Public;
    lob.attrs = vec![
        pub_attr("pragma_game_id", &rec.game_instance_id),
        pub_attr("pragma_host_player", &rec.host_player_id),
        pub_attr("pragma_host_ip", &rec.host_ip),
        pub_attr("pragma_host_port", &rec.host_port.to_string()),
        pub_attr("pragma_ext", &rec.ext),
    ];
    if let Some(lan_id) = rec.lan_id.as_deref() {
        if lan.is_owner(lan_id) {
            let _ = lan.update(lan_id, Some(&lob), &[], &[]);
        }
    } else if let Ok(created) = lan.create_lobby(lob) {
        rec.lan_id = Some(created.id);
    }
}

fn sync_game_to_lan(rec: &mut GameInstanceRec) {
    let had_lan = rec.lan_id.is_some();
    publish_game_to_lan(rec);
    if !had_lan && let Some(lan_id) = rec.lan_id.clone() {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
        if let Some(existing) = st.games.get_mut(&rec.game_instance_id) {
            existing.lan_id = Some(lan_id);
        }
    }
}

fn search_lan_lobbies(ns: &str) -> Vec<Lobby> {
    let Some(lan) = crate::net::lan_if_started() else {
        return Vec::new();
    };
    let sid = lan.search(Query::new(ns));
    let waiter = ws::register_search_waiter(sid);
    waiter.recv_timeout(SEARCH_TIMEOUT).unwrap_or_default()
}

fn broadcast_party_update(rec: &PartyRec) {
    let payload = Json::obj(vec![("party", rec.to_json())]);
    ws::broadcast_notification("PartyRpc.PartyDetailsUpdateV1Notification", payload);
}

fn broadcast_game_ready(rec: &GameInstanceRec) {
    let conn = rec.host_connection_details_json();
    ws::broadcast_notification(
        "GameInstanceRpc.HostConnectionDetailsV1Notification",
        Json::obj(vec![
            ("hostConnectionDetails", conn),
            ("gameInstanceId", Json::str(&rec.game_instance_id)),
        ]),
    );
    ws::broadcast_notification(
        "GameInstanceRpc.GameInstanceUpdateV1Notification",
        Json::obj(vec![("gameInstance", rec.to_json())]),
    );
}

/// Called by the `Front::Pragma` pump when a party invite P2P packet arrives over `pragma:invite`.
pub fn on_lan_party_invite(data: &[u8]) {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let Some(j) = Json::parse(text) else {
        return;
    };
    let Some(party_id) = j.get_str("partyId") else {
        return;
    };
    let invite = InviteRec {
        invite_id: j.get_str("inviteId").map(String::from).unwrap_or_else(uuid),
        party_id: clamp_str(party_id, 64),
        invite_code: clamp_str(j.get_str("inviteCode").unwrap_or(""), 16),
        inviter_id: clamp_str(j.get_str("inviterId").unwrap_or(""), 64),
        invitee_id: clamp_str(j.get_str("inviteeId").unwrap_or(""), 64),
    };
    let notif = Json::obj(vec![("partyInvite", invite.to_json())]);
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
        if st.invites.len() < MAX_INVITES {
            st.invites.insert(invite.invite_id.clone(), invite);
        }
    }
    ws::broadcast_notification("PartyRpc.InviteReceivedV1Notification", notif);
}

/// Called by the `Front::Pragma` pump when a `pragma.party` or `pragma.game` LAN lobby updates.
pub fn on_lan_lobby_updated(lobby: &Lobby) {
    if let Some(party) = PartyRec::from_lan_lobby(lobby) {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
        let is_current = st.current_party_id.as_deref() == Some(party.party_id.as_str());
        if st.parties.len() < MAX_PARTIES || st.parties.contains_key(&party.party_id) {
            st.parties.insert(party.party_id.clone(), party.clone());
        }
        drop(st);
        if is_current {
            broadcast_party_update(&party);
        }
    } else if let Some(game) = GameInstanceRec::from_lan_lobby(lobby) {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
        let is_current = st.current_game_id.as_deref() == Some(game.game_instance_id.as_str());
        if st.games.len() < MAX_GAMES || st.games.contains_key(&game.game_instance_id) {
            st.games.insert(game.game_instance_id.clone(), game.clone());
        }
        drop(st);
        if is_current {
            ws::broadcast_notification(
                "GameInstanceRpc.GameInstanceUpdateV1Notification",
                Json::obj(vec![("gameInstance", game.to_json())]),
            );
        }
    }
}

fn create_game_instance(
    local_peer: PeerId,
    local_player_id: &str,
    port_override: Option<u16>,
    ext_json: &str,
) -> GameInstanceRec {
    // Elect the party leader (or local player) as host and create a LAN game instance.
    let (host_player_id, host_peer, players) = {
        let st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
        if let Some(pid) = st.current_party_id.as_deref()
            && let Some(party) = st.parties.get(pid)
        {
            let leader = party
                .players
                .iter()
                .find(|p| p.is_leader)
                .map(|p| p.player_id.clone())
                .unwrap_or_else(|| local_player_id.to_string());
            let peer = peer_from_pragma_id(&leader).or(Some(local_peer));
            let plist: Vec<String> = party.players.iter().map(|p| p.player_id.clone()).collect();
            (leader, peer, plist)
        } else {
            (
                local_player_id.to_string(),
                Some(local_peer),
                vec![local_player_id.to_string()],
            )
        }
    };

    let mut game = GameInstanceRec {
        game_instance_id: uuid(),
        lan_id: None,
        host_player_id,
        host_ip: resolve_host_ip(host_peer),
        host_port: port_override.unwrap_or(DEFAULT_GAME_PORT),
        version: 1,
        ext: clamp_str(ext_json, MAX_EXT_LEN),
        players,
        linked: true,
    };
    publish_game_to_lan(&mut game);

    let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
    if st.games.len() >= MAX_GAMES
        && let Some(old_key) = st.games.keys().next().cloned()
    {
        st.games.remove(&old_key);
    }
    st.current_game_id = Some(game.game_instance_id.clone());
    st.games.insert(game.game_instance_id.clone(), game.clone());
    game
}

fn create_or_join_match_game_instance(
    local_peer: PeerId,
    local_player_id: &str,
    port_override: Option<u16>,
    ext_json: &str,
) -> GameInstanceRec {
    // Check if another LAN peer already advertised an open Pragma game instance.
    for lob in search_lan_lobbies(GAME_NS) {
        if let Some(mut game) = GameInstanceRec::from_lan_lobby(&lob) {
            if !game.players.iter().any(|p| p == local_player_id) {
                game.players.push(local_player_id.to_string());
            }
            if let Some(lan) = crate::net::lan_if_started() {
                let _ = lan.join(&lob);
            }
            let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
            if st.games.len() >= MAX_GAMES
                && !st.games.contains_key(&game.game_instance_id)
                && let Some(old_key) = st.games.keys().next().cloned()
            {
                st.games.remove(&old_key);
            }
            st.games.insert(game.game_instance_id.clone(), game.clone());
            st.current_game_id = Some(game.game_instance_id.clone());
            return game;
        }
    }

    create_game_instance(local_peer, local_player_id, port_override, ext_json)
}

fn join_party_by_id(
    pid: &str,
    local_player_id: String,
    local_social_id: String,
    local_name: String,
    local_disc: String,
) -> Option<PartyRec> {
    let mut found = {
        let st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
        st.parties.get(pid).cloned()
    };
    if found.is_none() {
        for lob in search_lan_lobbies(PARTY_NS) {
            if let Some(p) = PartyRec::from_lan_lobby(&lob)
                && p.party_id == pid
            {
                if let Some(lan) = crate::net::lan_if_started() {
                    let _ = lan.join(&lob);
                }
                found = Some(p);
                break;
            }
        }
    }
    let mut party = found?;
    if !party.players.iter().any(|p| p.player_id == local_player_id) {
        party.players.push(PartyPlayerRec {
            player_id: local_player_id,
            social_id: local_social_id,
            display_name: local_name,
            discriminator: local_disc,
            is_leader: false,
            is_ready: false,
            team_number: 0,
            ext: "{}".to_string(),
            zone_pings: BTreeMap::new(),
        });
        party.version += 1;
    }
    publish_party_to_lan(&mut party);
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
        if st.parties.len() >= MAX_PARTIES
            && !st.parties.contains_key(&party.party_id)
            && let Some(old_key) = st.parties.keys().next().cloned()
        {
            st.parties.remove(&old_key);
        }
        st.current_party_id = Some(party.party_id.clone());
        st.parties.insert(party.party_id.clone(), party.clone());
    }
    broadcast_party_update(&party);
    Some(party)
}

fn handle_party_rpc(request_id: u64, rpc_type: &str, payload: &Json) -> (u16, String) {
    let (local_peer, local_social_id, local_name, local_disc) = local_identity();
    let local_player_id = player_id_of(local_peer);
    let resp_type = response_type_for(rpc_type);

    match rpc_type {
        "PartyRpc.CreateV1Request" => {
            let ext = if payload.get("createRequestExt").is_null() {
                "{}".to_string()
            } else {
                clamp_str(&payload.get("createRequestExt").to_string(), MAX_EXT_LEN)
            };
            let player_ext = if payload.get("playerJoinRequestExt").is_null() {
                "{}".to_string()
            } else {
                clamp_str(
                    &payload.get("playerJoinRequestExt").to_string(),
                    MAX_EXT_LEN,
                )
            };
            let mut party = PartyRec {
                party_id: uuid(),
                lan_id: None,
                invite_code: random_text(INVITE_CODE_LEN, INVITE_CODE_ALPHABET),
                version: 1,
                ext,
                preferred_zones: vec!["local-lan".to_string()],
                in_matchmaking: false,
                players: vec![PartyPlayerRec {
                    player_id: local_player_id,
                    social_id: local_social_id,
                    display_name: local_name,
                    discriminator: local_disc,
                    is_leader: true,
                    is_ready: false,
                    team_number: 0,
                    ext: player_ext,
                    zone_pings: BTreeMap::new(),
                }],
            };
            publish_party_to_lan(&mut party);
            {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
                if st.parties.len() >= MAX_PARTIES
                    && let Some(old_key) = st.parties.keys().next().cloned()
                {
                    st.parties.remove(&old_key);
                }
                st.current_party_id = Some(party.party_id.clone());
                st.parties.insert(party.party_id.clone(), party.clone());
            }
            broadcast_party_update(&party);
            let body = Json::obj(vec![("party", party.to_json())]);
            (200, rpc_response(request_id, &resp_type, body))
        }
        "PartyRpc.SyncV1Request" | "PartyRpc.InitializeV1Request" => {
            let party_opt = {
                let st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
                st.current_party_id
                    .as_deref()
                    .and_then(|id| st.parties.get(id).cloned())
            };
            let body = match party_opt {
                Some(p) => Json::obj(vec![("party", p.to_json())]),
                None => Json::obj(vec![]),
            };
            (200, rpc_response(request_id, &resp_type, body))
        }
        "PartyRpc.JoinWithInviteCodeV1Request" => {
            let code = payload.get_str("inviteCode").unwrap_or("").trim();
            if code.is_empty() {
                return (
                    400,
                    rpc_error(
                        request_id,
                        "ERROR_INVALID_INVITE_CODE",
                        "missing inviteCode",
                    ),
                );
            }
            // Case-sensitive exact invite code match across local cache and LAN lobbies.
            let mut found = {
                let st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
                st.parties.values().find(|p| p.invite_code == code).cloned()
            };
            if found.is_none() {
                for lob in search_lan_lobbies(PARTY_NS) {
                    if let Some(p) = PartyRec::from_lan_lobby(&lob)
                        && p.invite_code == code
                    {
                        if let Some(lan) = crate::net::lan_if_started() {
                            let _ = lan.join(&lob);
                        }
                        found = Some(p);
                        break;
                    }
                }
            }
            let Some(mut party) = found else {
                return (
                    404,
                    rpc_error(
                        request_id,
                        "ERROR_PARTY_NOT_FOUND",
                        "party invite code not found",
                    ),
                );
            };
            if !party.players.iter().any(|p| p.player_id == local_player_id) {
                party.players.push(PartyPlayerRec {
                    player_id: local_player_id,
                    social_id: local_social_id,
                    display_name: local_name,
                    discriminator: local_disc,
                    is_leader: false,
                    is_ready: false,
                    team_number: 0,
                    ext: "{}".to_string(),
                    zone_pings: BTreeMap::new(),
                });
                party.version += 1;
            }
            publish_party_to_lan(&mut party);
            {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
                if st.parties.len() >= MAX_PARTIES
                    && !st.parties.contains_key(&party.party_id)
                    && let Some(old_key) = st.parties.keys().next().cloned()
                {
                    st.parties.remove(&old_key);
                }
                st.current_party_id = Some(party.party_id.clone());
                st.parties.insert(party.party_id.clone(), party.clone());
            }
            broadcast_party_update(&party);
            (
                200,
                rpc_response(
                    request_id,
                    &resp_type,
                    Json::obj(vec![("party", party.to_json())]),
                ),
            )
        }
        "PartyRpc.JoinWithPartyIdV1Request" => {
            let pid = payload.get_str("partyId").unwrap_or("").trim();
            if pid.is_empty() {
                return (
                    400,
                    rpc_error(request_id, "ERROR_INVALID_PARTY_ID", "missing partyId"),
                );
            }
            let Some(party) = join_party_by_id(
                pid,
                local_player_id,
                local_social_id,
                local_name,
                local_disc,
            ) else {
                return (
                    404,
                    rpc_error(request_id, "ERROR_PARTY_NOT_FOUND", "party not found"),
                );
            };
            (
                200,
                rpc_response(
                    request_id,
                    &resp_type,
                    Json::obj(vec![("party", party.to_json())]),
                ),
            )
        }
        "PartyRpc.SendInviteV1Request" => {
            let invitee_id = clamp_str(
                payload
                    .get_str("inviteeId")
                    .or_else(|| payload.get_str("playerId"))
                    .unwrap_or(""),
                64,
            );
            let party = {
                let st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
                st.current_party_id
                    .as_deref()
                    .and_then(|id| st.parties.get(id).cloned())
            };
            let Some(party) = party else {
                return (
                    404,
                    rpc_error(
                        request_id,
                        "ERROR_PARTY_NOT_FOUND",
                        "not currently in a party",
                    ),
                );
            };
            let invite = InviteRec {
                invite_id: uuid(),
                party_id: party.party_id.clone(),
                invite_code: party.invite_code.clone(),
                inviter_id: local_player_id.clone(),
                invitee_id: invitee_id.clone(),
            };
            {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
                if st.invites.len() < MAX_INVITES {
                    st.invites.insert(invite.invite_id.clone(), invite.clone());
                }
            }
            let wire = invite.to_json().to_string();
            if let Some(target_peer) = peer_from_pragma_id(&invitee_id)
                && let Some(lan) = crate::net::lan_if_started()
            {
                if target_peer == lan.me() {
                    ws::broadcast_notification(
                        "PartyRpc.InviteReceivedV1Notification",
                        Json::obj(vec![("partyInvite", invite.to_json())]),
                    );
                } else {
                    let _ = lan.send(
                        target_peer,
                        INVITE_SOCK,
                        0,
                        wire.as_bytes(),
                        true,
                        true,
                        true,
                    );
                }
            }
            let body = Json::obj(vec![("inviteId", Json::str(invite.invite_id))]);
            (200, rpc_response(request_id, &resp_type, body))
        }
        "PartyRpc.RespondToInviteV1Request" => {
            let invite_id = payload.get_str("inviteId").unwrap_or("").trim();
            let accept = payload.get_bool("accept").unwrap_or(true);
            let invite = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer")
                .invites
                .remove(invite_id);
            if accept && let Some(inv) = invite {
                let Some(party) = join_party_by_id(
                    &inv.party_id,
                    local_player_id,
                    local_social_id,
                    local_name,
                    local_disc,
                ) else {
                    return (
                        404,
                        rpc_error(request_id, "ERROR_PARTY_NOT_FOUND", "party not found"),
                    );
                };
                return (
                    200,
                    rpc_response(
                        request_id,
                        &resp_type,
                        Json::obj(vec![("party", party.to_json())]),
                    ),
                );
            }
            (200, rpc_response(request_id, &resp_type, Json::obj(vec![])))
        }
        "PartyRpc.RevokeInviteV1Request" => {
            let invite_id = payload.get_str("inviteId").unwrap_or("").trim();
            lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer")
                .invites
                .remove(invite_id);
            (200, rpc_response(request_id, &resp_type, Json::obj(vec![])))
        }
        "PartyRpc.UpdatePartyV1Request" => {
            let updated = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
                let cur = st.current_party_id.clone();
                cur.as_deref().and_then(|pid| {
                    let party = st.parties.get_mut(pid)?;
                    let ext_val = payload.get("requestExt");
                    if !ext_val.is_null() {
                        party.ext = clamp_str(&ext_val.to_string(), MAX_EXT_LEN);
                    }
                    party.version += 1;
                    Some(party.clone())
                })
            };
            if let Some(mut party) = updated {
                sync_party_to_lan(&mut party);
                broadcast_party_update(&party);
                return (
                    200,
                    rpc_response(
                        request_id,
                        &resp_type,
                        Json::obj(vec![("party", party.to_json())]),
                    ),
                );
            }
            (200, rpc_response(request_id, &resp_type, Json::obj(vec![])))
        }
        "PartyRpc.UpdatePartyPlayerV1Request" => {
            let updated = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
                let cur = st.current_party_id.clone();
                cur.as_deref().and_then(|pid| {
                    let party = st.parties.get_mut(pid)?;
                    if let Some(pl) = party
                        .players
                        .iter_mut()
                        .find(|p| p.player_id == local_player_id)
                    {
                        let ext_val = payload.get("requestExt");
                        if !ext_val.is_null() {
                            pl.ext = clamp_str(&ext_val.to_string(), MAX_EXT_LEN);
                        }
                        if let Some(team) = payload.get_i32("teamNumber") {
                            pl.team_number = team;
                        }
                    }
                    party.version += 1;
                    Some(party.clone())
                })
            };
            if let Some(mut party) = updated {
                sync_party_to_lan(&mut party);
                broadcast_party_update(&party);
                return (
                    200,
                    rpc_response(
                        request_id,
                        &resp_type,
                        Json::obj(vec![("party", party.to_json())]),
                    ),
                );
            }
            (200, rpc_response(request_id, &resp_type, Json::obj(vec![])))
        }
        "PartyRpc.SetReadyStateV1Request" => {
            let ready = payload.get_bool("ready").unwrap_or(true);
            let updated = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
                let cur = st.current_party_id.clone();
                cur.as_deref().and_then(|pid| {
                    let party = st.parties.get_mut(pid)?;
                    if let Some(pl) = party
                        .players
                        .iter_mut()
                        .find(|p| p.player_id == local_player_id)
                    {
                        pl.is_ready = ready;
                    }
                    party.version += 1;
                    Some(party.clone())
                })
            };
            if let Some(mut party) = updated {
                sync_party_to_lan(&mut party);
                broadcast_party_update(&party);
            }
            (200, rpc_response(request_id, &resp_type, Json::obj(vec![])))
        }
        "PartyRpc.SetPreferredGameServerZonesV1Request" => {
            let zones: Vec<String> = payload
                .get("gameServerZones")
                .as_arr()
                .iter()
                .filter_map(|v| v.as_str().map(|s| clamp_str(s, 64)))
                .filter(|s| !s.is_empty())
                .take(MAX_ZONES)
                .collect();
            let updated = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
                let cur = st.current_party_id.clone();
                cur.as_deref().and_then(|pid| {
                    let party = st.parties.get_mut(pid)?;
                    if !zones.is_empty() {
                        party.preferred_zones = zones;
                    }
                    party.version += 1;
                    Some(party.clone())
                })
            };
            if let Some(mut party) = updated {
                sync_party_to_lan(&mut party);
                broadcast_party_update(&party);
            }
            (200, rpc_response(request_id, &resp_type, Json::obj(vec![])))
        }
        "PartyRpc.SetGameServerZoneToPingV1Request" => {
            let updated = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
                let cur = st.current_party_id.clone();
                cur.as_deref().and_then(|pid| {
                    let party = st.parties.get_mut(pid)?;
                    if let Some(pl) = party
                        .players
                        .iter_mut()
                        .find(|p| p.player_id == local_player_id)
                    {
                        pl.zone_pings.clear();
                        for (z, v) in payload.get("zoneToPing").as_obj() {
                            if pl.zone_pings.len() < MAX_ZONES {
                                pl.zone_pings
                                    .insert(clamp_str(z, 64), v.as_i64().unwrap_or(1) as i32);
                            }
                        }
                    }
                    party.version += 1;
                    Some(party.clone())
                })
            };
            if let Some(mut party) = updated {
                sync_party_to_lan(&mut party);
                broadcast_party_update(&party);
            }
            (200, rpc_response(request_id, &resp_type, Json::obj(vec![])))
        }
        "PartyRpc.AssignLeaderV1Request" => {
            let new_leader = payload.get_str("playerId").unwrap_or("").trim();
            let updated = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
                let cur = st.current_party_id.clone();
                cur.as_deref().and_then(|pid| {
                    let party = st.parties.get_mut(pid)?;
                    if party.players.iter().any(|p| p.player_id == new_leader) {
                        for pl in &mut party.players {
                            pl.is_leader = pl.player_id == new_leader;
                        }
                        party.version += 1;
                    }
                    Some(party.clone())
                })
            };
            if let Some(mut party) = updated {
                sync_party_to_lan(&mut party);
                broadcast_party_update(&party);
            }
            (200, rpc_response(request_id, &resp_type, Json::obj(vec![])))
        }
        "PartyRpc.LeaveV1Request" => {
            let left = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
                let cur = st.current_party_id.take();
                cur.and_then(|pid| {
                    let mut party = st.parties.remove(&pid)?;
                    party.players.retain(|p| p.player_id != local_player_id);
                    if !party.players.is_empty() {
                        if !party.players.iter().any(|p| p.is_leader)
                            && let Some(first) = party.players.first_mut()
                        {
                            first.is_leader = true;
                        }
                        st.parties.insert(pid, party.clone());
                    }
                    Some(party)
                })
            };
            if let Some(party) = left {
                if let Some(lan_id) = party.lan_id.as_deref()
                    && let Some(lan) = crate::net::lan_if_started()
                {
                    let _ = lan.leave(lan_id);
                }
                ws::broadcast_notification(
                    "PartyRpc.RemovedV1Notification",
                    Json::obj(vec![
                        ("partyId", Json::str(party.party_id)),
                        ("removalReason", Json::str("LEFT")),
                    ]),
                );
            }
            (200, rpc_response(request_id, &resp_type, Json::obj(vec![])))
        }
        "PartyRpc.KickV1Request" => {
            let target = payload.get_str("playerId").unwrap_or("").trim();
            let kicked_self = target == local_player_id;
            let updated = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
                let cur = if kicked_self {
                    st.current_party_id.take()
                } else {
                    st.current_party_id.clone()
                };
                cur.and_then(|pid| {
                    let mut party = st.parties.remove(&pid)?;
                    party.players.retain(|p| p.player_id != target);
                    if !party.players.is_empty() {
                        if !party.players.iter().any(|p| p.is_leader)
                            && let Some(first) = party.players.first_mut()
                        {
                            first.is_leader = true;
                        }
                        party.version += 1;
                        st.parties.insert(pid, party.clone());
                    }
                    Some(party)
                })
            };
            if let Some(mut party) = updated {
                if kicked_self {
                    if let Some(lan_id) = party.lan_id.as_deref()
                        && let Some(lan) = crate::net::lan_if_started()
                    {
                        let _ = lan.leave(lan_id);
                    }
                    ws::broadcast_notification(
                        "PartyRpc.RemovedV1Notification",
                        Json::obj(vec![
                            ("partyId", Json::str(party.party_id)),
                            ("removalReason", Json::str("KICKED")),
                        ]),
                    );
                } else {
                    sync_party_to_lan(&mut party);
                    broadcast_party_update(&party);
                }
            }
            (200, rpc_response(request_id, &resp_type, Json::obj(vec![])))
        }
        "PartyRpc.EnterMatchmakingV1Request" => {
            let ext = payload.get("ext").to_string();
            let mm_id = uuid();
            let updated_party = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
                st.matchmaking_id = Some(mm_id.clone());
                let cur = st.current_party_id.clone();
                cur.as_deref().and_then(|pid| {
                    let party = st.parties.get_mut(pid)?;
                    party.in_matchmaking = true;
                    party.version += 1;
                    Some(party.clone())
                })
            };
            if let Some(mut party) = updated_party {
                sync_party_to_lan(&mut party);
                broadcast_party_update(&party);
            }
            let game = create_or_join_match_game_instance(local_peer, &local_player_id, None, &ext);
            broadcast_game_ready(&game);
            let body = Json::obj(vec![
                ("matchmakingId", Json::str(mm_id)),
                ("gameInstanceId", Json::str(game.game_instance_id)),
            ]);
            (200, rpc_response(request_id, &resp_type, body))
        }
        "PartyRpc.LeaveMatchmakingV1Request" => {
            let updated_party = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
                st.matchmaking_id = None;
                let cur = st.current_party_id.clone();
                cur.as_deref().and_then(|pid| {
                    let party = st.parties.get_mut(pid)?;
                    party.in_matchmaking = false;
                    party.version += 1;
                    Some(party.clone())
                })
            };
            if let Some(mut party) = updated_party {
                sync_party_to_lan(&mut party);
                broadcast_party_update(&party);
            }
            (200, rpc_response(request_id, &resp_type, Json::obj(vec![])))
        }
        _ => (200, rpc_response(request_id, &resp_type, Json::obj(vec![]))),
    }
}

fn handle_matchmaking_rpc(request_id: u64, rpc_type: &str, payload: &Json) -> (u16, String) {
    let (local_peer, _, _, _) = local_identity();
    let local_player_id = player_id_of(local_peer);
    let resp_type = response_type_for(rpc_type);

    match rpc_type {
        "MatchmakingRpc.EnterMatchmakingV2Request" | "MatchmakingRpc.EnterMatchmakingV1Request" => {
            let ext = payload.get("ext").to_string();
            let mm_id = uuid();
            lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer").matchmaking_id =
                Some(mm_id.clone());
            let game = create_or_join_match_game_instance(local_peer, &local_player_id, None, &ext);
            broadcast_game_ready(&game);
            let body = Json::obj(vec![
                ("matchmakingId", Json::str(mm_id)),
                ("gameInstanceId", Json::str(game.game_instance_id)),
            ]);
            (200, rpc_response(request_id, &resp_type, body))
        }
        "MatchmakingRpc.LeaveMatchmakingV1Request" | "MatchmakingRpc.LeaveMatchmakingV2Request" => {
            lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer").matchmaking_id = None;
            (200, rpc_response(request_id, &resp_type, Json::obj(vec![])))
        }
        "MatchmakingRpc.GetMatchmakingInfoV2Request"
        | "MatchmakingRpc.QueryMatchmakingStatusV1Request" => {
            let st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
            let in_mm = st.matchmaking_id.is_some();
            let body = Json::obj(vec![
                ("inMatchmaking", Json::Bool(in_mm)),
                (
                    "matchmakingId",
                    Json::str(st.matchmaking_id.as_deref().unwrap_or("")),
                ),
                ("queueInfo", Json::Arr(Vec::new())),
            ]);
            (200, rpc_response(request_id, &resp_type, body))
        }
        _ => (200, rpc_response(request_id, &resp_type, Json::obj(vec![]))),
    }
}

fn handle_game_instance_rpc(request_id: u64, rpc_type: &str, payload: &Json) -> (u16, String) {
    let (local_peer, _, _, _) = local_identity();
    let local_player_id = player_id_of(local_peer);
    let resp_type = response_type_for(rpc_type);

    match rpc_type {
        "GameInstanceRpc.CreateV1Request" | "GameInstanceRpc.CreateAndLinkV1Request" => {
            let port = payload.get_u16("port");
            let ext = payload.get("ext").to_string();
            let game = create_game_instance(local_peer, &local_player_id, port, &ext);
            broadcast_game_ready(&game);
            let body = Json::obj(vec![
                ("gameInstanceId", Json::str(&game.game_instance_id)),
                ("gameInstance", game.to_json()),
                ("hostConnectionDetails", game.host_connection_details_json()),
            ]);
            (200, rpc_response(request_id, &resp_type, body))
        }
        "GameInstanceRpc.JoinGameInstanceV1Request" => {
            let gid = payload.get_str("gameInstanceId").unwrap_or("").trim();
            let mut found = {
                let st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
                if gid.is_empty() {
                    st.current_game_id
                        .as_deref()
                        .and_then(|id| st.games.get(id).cloned())
                } else {
                    st.games.get(gid).cloned()
                }
            };
            if found.is_none() {
                for lob in search_lan_lobbies(GAME_NS) {
                    if let Some(g) = GameInstanceRec::from_lan_lobby(&lob)
                        && (gid.is_empty() || g.game_instance_id == gid)
                    {
                        if let Some(lan) = crate::net::lan_if_started() {
                            let _ = lan.join(&lob);
                        }
                        found = Some(g);
                        break;
                    }
                }
            }
            let Some(mut game) = found else {
                return (
                    404,
                    rpc_error(
                        request_id,
                        "ERROR_GAME_INSTANCE_NOT_FOUND",
                        "game instance not found",
                    ),
                );
            };
            if !game.players.iter().any(|p| p == &local_player_id) {
                game.players.push(local_player_id);
                game.version += 1;
            }
            {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
                if st.games.len() >= MAX_GAMES
                    && !st.games.contains_key(&game.game_instance_id)
                    && let Some(old_key) = st.games.keys().next().cloned()
                {
                    st.games.remove(&old_key);
                }
                st.current_game_id = Some(game.game_instance_id.clone());
                st.games.insert(game.game_instance_id.clone(), game.clone());
            }
            broadcast_game_ready(&game);
            let body = Json::obj(vec![
                ("gameInstance", game.to_json()),
                ("hostConnectionDetails", game.host_connection_details_json()),
            ]);
            (200, rpc_response(request_id, &resp_type, body))
        }
        "GameInstanceRpc.SyncV1Request" | "GameInstanceRpc.GetGameInstanceCacheV1Request" => {
            let game_opt = {
                let st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
                st.current_game_id
                    .as_deref()
                    .and_then(|id| st.games.get(id).cloned())
            };
            let body = match game_opt {
                Some(g) => Json::obj(vec![
                    ("gameInstance", g.to_json()),
                    ("hostConnectionDetails", g.host_connection_details_json()),
                ]),
                None => Json::obj(vec![]),
            };
            (200, rpc_response(request_id, &resp_type, body))
        }
        "GameInstanceRpc.UpdateGameInstanceV1Request" => {
            let updated = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
                let cur = st.current_game_id.clone();
                cur.as_deref().and_then(|gid| {
                    let g = st.games.get_mut(gid)?;
                    if !payload.get("ext").is_null() {
                        g.ext = clamp_str(&payload.get("ext").to_string(), MAX_EXT_LEN);
                    }
                    g.version += 1;
                    Some(g.clone())
                })
            };
            if let Some(mut g) = updated {
                sync_game_to_lan(&mut g);
                ws::broadcast_notification(
                    "GameInstanceRpc.GameInstanceUpdateV1Notification",
                    Json::obj(vec![("gameInstance", g.to_json())]),
                );
                return (
                    200,
                    rpc_response(
                        request_id,
                        &resp_type,
                        Json::obj(vec![("gameInstance", g.to_json())]),
                    ),
                );
            }
            (200, rpc_response(request_id, &resp_type, Json::obj(vec![])))
        }
        "GameInstanceRpc.LeaveV1Request"
        | "GameInstanceRpc.DeclineReconnectV1Request"
        | "GameInstanceRpc.EndGameV1Request" => {
            let left = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
                let target = payload
                    .get_str("gameInstanceId")
                    .map(String::from)
                    .or_else(|| st.current_game_id.take());
                if st.current_game_id == target {
                    st.current_game_id = None;
                }
                target.and_then(|gid| st.games.remove(&gid))
            };
            if let Some(g) = left
                && let Some(lan_id) = g.lan_id.as_deref()
                && let Some(lan) = crate::net::lan_if_started()
            {
                let _ = lan.leave(lan_id);
            }
            (200, rpc_response(request_id, &resp_type, Json::obj(vec![])))
        }
        "GameInstanceRpc.LinkV1Request"
        | "GameInstanceRpc.UnlinkV1Request"
        | "GameInstanceRpc.ConnectPlayersV1Request"
        | "GameInstanceRpc.ConnectMorePlayersV1Request"
        | "GameInstanceRpc.GameKeepAliveV1Request" => {
            let gid = payload.get_str("gameInstanceId").unwrap_or("").trim();
            if !gid.is_empty() {
                let mut host_changed = false;
                let snapshot = {
                    let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
                    st.games.get_mut(gid).map(|g| {
                        if rpc_type == "GameInstanceRpc.LinkV1Request" {
                            g.linked = true;
                        } else if rpc_type == "GameInstanceRpc.UnlinkV1Request" {
                            g.linked = false;
                        }
                        if let Some(port) = payload.get_u16("port") {
                            g.host_port = port;
                            host_changed = true;
                        }
                        if let Some(host_ip) = payload
                            .get_str("hostname")
                            .or_else(|| payload.get_str("hostName"))
                            && !host_ip.trim().is_empty()
                        {
                            g.host_ip = clamp_str(host_ip, 128);
                            host_changed = true;
                        }
                        g.clone()
                    })
                };
                if let Some(mut snap) = snapshot {
                    if host_changed {
                        sync_game_to_lan(&mut snap);
                    }
                    if rpc_type == "GameInstanceRpc.ConnectPlayersV1Request"
                        || rpc_type == "GameInstanceRpc.ConnectMorePlayersV1Request"
                    {
                        broadcast_game_ready(&snap);
                    }
                }
            }
            (200, rpc_response(request_id, &resp_type, Json::obj(vec![])))
        }
        "GameInstanceRpc.VerifyPlayerPartnerV1Request" => {
            let pid = payload.get_str("playerId").unwrap_or(&local_player_id);
            let body = Json::obj(vec![
                ("playerId", Json::str(pid)),
                ("verified", Json::Bool(true)),
            ]);
            (200, rpc_response(request_id, &resp_type, body))
        }
        _ => (200, rpc_response(request_id, &resp_type, Json::obj(vec![]))),
    }
}

/// Dispatches `PartyRpc.*`, `MatchmakingRpc.*`, and `GameInstanceRpc.*`.
pub fn handle_rpc(request_id: u64, rpc_type: &str, payload: &Json) -> (u16, String) {
    if rpc_type.starts_with("PartyRpc.") {
        handle_party_rpc(request_id, rpc_type, payload)
    } else if rpc_type.starts_with("MatchmakingRpc.") {
        handle_matchmaking_rpc(request_id, rpc_type, payload)
    } else {
        handle_game_instance_rpc(request_id, rpc_type, payload)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_guard() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: OnceLock<std::sync::Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[test]
    fn party_create_invite_code_join_and_leave() {
        let _g = test_guard();
        let (c1, b1) = handle_rpc(1, "PartyRpc.CreateV1Request", &Json::obj(vec![]));
        assert_eq!(c1, 200);
        let j1 = Json::parse(&b1).expect("json");
        let party = j1.get("response").get("payload").get("party");
        let code = party.get_str("inviteCode").expect("inviteCode").to_string();
        assert_eq!(code.len(), INVITE_CODE_LEN);
        assert!(
            code.chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        );

        // Case-sensitive invite code check: lowercase must fail with 404.
        let lower = code.to_ascii_lowercase();
        let (c_bad, _) = handle_rpc(
            2,
            "PartyRpc.JoinWithInviteCodeV1Request",
            &Json::obj(vec![("inviteCode", Json::str(lower))]),
        );
        assert_eq!(c_bad, 404);

        let (c_ok, _) = handle_rpc(
            3,
            "PartyRpc.JoinWithInviteCodeV1Request",
            &Json::obj(vec![("inviteCode", Json::str(code))]),
        );
        assert_eq!(c_ok, 200);

        let (c_mm, b_mm) = handle_rpc(4, "PartyRpc.EnterMatchmakingV1Request", &Json::obj(vec![]));
        assert_eq!(c_mm, 200);
        let j_mm = Json::parse(&b_mm).expect("json");
        assert!(
            j_mm.get("response")
                .get("payload")
                .get_str("gameInstanceId")
                .is_some()
        );

        let (c_sync, b_sync) = handle_rpc(5, "GameInstanceRpc.SyncV1Request", &Json::obj(vec![]));
        assert_eq!(c_sync, 200);
        let j_sync = Json::parse(&b_sync).expect("json");
        let conn = j_sync
            .get("response")
            .get("payload")
            .get("hostConnectionDetails");
        assert!(conn.get_str("hostIp").is_some_and(|ip| !ip.is_empty()));
        assert_eq!(
            conn.get("port").as_i64(),
            Some(i64::from(DEFAULT_GAME_PORT))
        );

        let (c_leave, _) = handle_rpc(6, "PartyRpc.LeaveV1Request", &Json::obj(vec![]));
        assert_eq!(c_leave, 200);
    }

    #[test]
    fn respond_to_invite_returns_respond_response_type_and_joins_party() {
        let _g = test_guard();
        let (c1, b1) = handle_rpc(10, "PartyRpc.CreateV1Request", &Json::obj(vec![]));
        assert_eq!(c1, 200);
        let party_id = Json::parse(&b1)
            .expect("json")
            .get("response")
            .get("payload")
            .get("party")
            .get_str("partyId")
            .expect("partyId")
            .to_string();

        let (c_inv, b_inv) = handle_rpc(
            11,
            "PartyRpc.SendInviteV1Request",
            &Json::obj(vec![("inviteeId", Json::str("peer-2"))]),
        );
        assert_eq!(c_inv, 200);
        let invite_id = Json::parse(&b_inv)
            .expect("json")
            .get("response")
            .get("payload")
            .get_str("inviteId")
            .expect("inviteId")
            .to_string();

        let (c_resp, b_resp) = handle_rpc(
            12,
            "PartyRpc.RespondToInviteV1Request",
            &Json::obj(vec![
                ("inviteId", Json::str(invite_id)),
                ("accept", Json::Bool(true)),
            ]),
        );
        assert_eq!(c_resp, 200);
        let j_resp = Json::parse(&b_resp).expect("json");
        assert_eq!(
            j_resp.get("response").get_str("type"),
            Some("PartyRpc.RespondToInviteV1Response")
        );
        assert_eq!(
            j_resp
                .get("response")
                .get("payload")
                .get("party")
                .get_str("partyId"),
            Some(party_id.as_str())
        );

        let _ = handle_rpc(13, "PartyRpc.LeaveV1Request", &Json::obj(vec![]));
    }

    #[test]
    fn kick_self_clears_current_party_and_create_game_honors_port() {
        let _g = test_guard();
        let (local_peer, _, _, _) = local_identity();
        let local_pid = player_id_of(local_peer);

        let (c1, _) = handle_rpc(20, "PartyRpc.CreateV1Request", &Json::obj(vec![]));
        assert_eq!(c1, 200);

        let (c_kick, _) = handle_rpc(
            21,
            "PartyRpc.KickV1Request",
            &Json::obj(vec![("playerId", Json::str(local_pid))]),
        );
        assert_eq!(c_kick, 200);

        let (c_sync, b_sync) = handle_rpc(22, "PartyRpc.SyncV1Request", &Json::obj(vec![]));
        assert_eq!(c_sync, 200);
        let j_sync = Json::parse(&b_sync).expect("json");
        assert!(j_sync.get("response").get("payload").get("party").is_null());

        let (c_gi, b_gi) = handle_rpc(
            23,
            "GameInstanceRpc.CreateV1Request",
            &Json::obj(vec![
                ("port", Json::int(9001)),
                ("ext", Json::obj(vec![("mode", Json::str("coop"))])),
            ]),
        );
        assert_eq!(c_gi, 200);
        let j_gi = Json::parse(&b_gi).expect("json");
        assert_eq!(
            j_gi.get("response")
                .get("payload")
                .get("hostConnectionDetails")
                .get("port")
                .as_i64(),
            Some(9001)
        );
    }

    #[test]
    fn from_lan_lobby_prunes_departed_members_promotes_leader_and_keeps_metadata() {
        let peer_a = PeerId([0x11; 16]);
        let peer_b = PeerId([0x22; 16]);
        let pid_a = player_id_of(peer_a);
        let pid_b = player_id_of(peer_b);

        let players_json = Json::Arr(vec![
            PartyPlayerRec {
                player_id: pid_a.clone(),
                social_id: pid_a,
                display_name: "Alice".to_string(),
                discriminator: "0001".to_string(),
                is_leader: true,
                is_ready: true,
                team_number: 0,
                ext: "{}".to_string(),
                zone_pings: BTreeMap::new(),
            }
            .to_json(),
            PartyPlayerRec {
                player_id: pid_b.clone(),
                social_id: pid_b.clone(),
                display_name: "Bob".to_string(),
                discriminator: "0002".to_string(),
                is_leader: false,
                is_ready: true,
                team_number: 1,
                ext: "{}".to_string(),
                zone_pings: BTreeMap::new(),
            }
            .to_json(),
        ])
        .to_string();

        let mut lob = Lobby::new(PARTY_NS);
        lob.id = "lan-1".to_string();
        lob.attrs = vec![
            pub_attr("pragma_party_id", "party-1"),
            pub_attr("pragma_invite_code", "ABCDEF"),
            pub_attr("pragma_version", "3"),
            pub_attr("pragma_ext", "{}"),
            pub_attr("pragma_players", &players_json),
            pub_attr("pragma_zones", r#"["us-east","eu-west"]"#),
            pub_attr("pragma_in_matchmaking", "true"),
        ];
        // Only peer_b remains in the LAN lobby; former leader peer_a departed.
        lob.members = vec![peerparty_core::Member {
            id: peer_b,
            attrs: Vec::new(),
        }];

        let rec = PartyRec::from_lan_lobby(&lob).expect("party");
        assert_eq!(rec.players.len(), 1);
        assert_eq!(rec.players[0].player_id, pid_b);
        assert!(rec.players[0].is_leader);
        assert_eq!(rec.preferred_zones, vec!["us-east", "eu-west"]);
        assert!(rec.in_matchmaking);
    }
}
