//! Pragma Engine `PartyRpc.*`, `MatchmakingRpc.*`, and `GameInstanceRpc.*`
//! backed by PeerParty LAN lobbies (`pragma.party`, `pragma.game`) and P2P
//! invite packets (`pragma:invite`).

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::OnceLock;
use std::time::Duration;

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Lobby, PeerId, Permission, Query};

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::encoding::{random_text, uuid};
use crate::util::json::Json;

use super::auth::{
    DEFAULT_GAME_SHARD_ID, discriminator_of, local_identity, player_id_of, resolve_display_name,
};
use super::{GAME_NS, INVITE_SOCK, PARTY_NS, ws};

const INVITE_CODE_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const INVITE_CODE_LEN: usize = 6;
const DEFAULT_GAME_PORT: u16 = 7777;
const MAX_PARTIES: usize = 64;
const MAX_PARTY_PLAYERS: usize = 64;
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
                if players.len() >= MAX_PARTY_PLAYERS {
                    break;
                }
                if let Some(p) = PartyPlayerRec::from_json(item) {
                    players.push(p);
                }
            }
        }
        if !l.members.is_empty() {
            let live_ids: Vec<String> = l.members.iter().map(|m| player_id_of(m.id)).collect();
            players.retain(|p| live_ids.contains(&p.player_id));
            for m in &l.members {
                if players.len() >= MAX_PARTY_PLAYERS {
                    break;
                }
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
    party_order: VecDeque<String>,
    current_party_id: Option<String>,
    invites: HashMap<String, InviteRec>,
    invite_order: VecDeque<String>,
    invite_last: HashMap<String, std::time::Instant>,
    games: HashMap<String, GameInstanceRec>,
    game_order: VecDeque<String>,
    current_game_id: Option<String>,
    matchmaking_id: Option<String>,
}

impl MpState {
    fn insert_party(&mut self, party: PartyRec) {
        let key = party.party_id.clone();
        self.current_party_id = Some(key.clone());
        crate::util::baas::bounded_fifo_insert(
            &mut self.parties,
            &mut self.party_order,
            key,
            party,
            MAX_PARTIES,
            false,
        );
    }

    fn insert_game(&mut self, game: GameInstanceRec) {
        let key = game.game_instance_id.clone();
        self.current_game_id = Some(key.clone());
        crate::util::baas::bounded_fifo_insert(
            &mut self.games,
            &mut self.game_order,
            key,
            game,
            MAX_GAMES,
            false,
        );
    }
}

fn state() -> &'static Mutex<MpState> {
    static STATE: OnceLock<Mutex<MpState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("pragma.multiplayer", MpState::default()))
}

use crate::util::baas::{attr_string as attr_str, clamp_trimmed_chars as clamp_str, pub_attr};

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

fn upsert_lan_lobby(
    ns: &str,
    id: &str,
    max_members: u32,
    attrs: Vec<peerparty_core::Attr>,
    lan_id: &mut Option<String>,
) {
    let Some(lan) = crate::net::lan_if_started() else {
        return;
    };
    let mut lob = Lobby::new(ns);
    lob.id = id.to_string();
    lob.max_members = max_members;
    lob.permission = Permission::Public;
    lob.attrs = attrs;
    if let Some(existing_id) = lan_id.as_deref() {
        if lan.is_owner(existing_id)
            && let Err(e) = lan.update(existing_id, Some(&lob), &[], &[])
        {
            crate::log!("pragma multiplayer: lan.update failed for {existing_id}: {e:?}");
        }
    } else if let Ok(created) = lan.create_lobby(lob) {
        *lan_id = Some(created.id);
    }
}

fn publish_party_to_lan(rec: &mut PartyRec) {
    let players_json =
        Json::Arr(rec.players.iter().map(PartyPlayerRec::to_json).collect()).to_string();
    let zones_json = Json::Arr(rec.preferred_zones.iter().map(Json::str).collect()).to_string();
    let attrs = vec![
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
    upsert_lan_lobby(PARTY_NS, &rec.party_id, 16, attrs, &mut rec.lan_id);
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
    let attrs = vec![
        pub_attr("pragma_game_id", &rec.game_instance_id),
        pub_attr("pragma_host_player", &rec.host_player_id),
        pub_attr("pragma_host_ip", &rec.host_ip),
        pub_attr("pragma_host_port", &rec.host_port.to_string()),
        pub_attr("pragma_ext", &rec.ext),
    ];
    upsert_lan_lobby(GAME_NS, &rec.game_instance_id, 32, attrs, &mut rec.lan_id);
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
pub fn on_lan_party_invite(from: peerparty_core::PeerId, data: &[u8]) {
    let Some(lan) = crate::net::lan_if_started() else {
        return;
    };
    if !lan.peers().iter().any(|(p, _)| *p == from) {
        return;
    }
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let Some(j) = Json::parse(text) else {
        return;
    };
    let Some(party_id) = j.get_str("partyId") else {
        return;
    };
    let sender_key = super::auth::social_id_of(from);
    let invite = InviteRec {
        invite_id: j.get_str("inviteId").map(String::from).unwrap_or_else(uuid),
        party_id: clamp_str(party_id, 64),
        invite_code: clamp_str(j.get_str("inviteCode").unwrap_or(""), 16),
        inviter_id: clamp_str(&sender_key, 64),
        invitee_id: clamp_str(j.get_str("inviteeId").unwrap_or(""), 64),
    };
    let notif = Json::obj(vec![("partyInvite", invite.to_json())]);
    let stored = {
        const INVITE_COOLDOWN: Duration = Duration::from_secs(2);
        const MAX_SENDERS: usize = 64;
        let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
        let now = std::time::Instant::now();
        if st
            .invite_last
            .get(&sender_key)
            .is_some_and(|t| now.duration_since(*t) < INVITE_COOLDOWN)
        {
            return;
        }
        if st.invite_last.len() >= MAX_SENDERS && !st.invite_last.contains_key(&sender_key) {
            st.invite_last
                .retain(|_, t| now.duration_since(*t) < INVITE_COOLDOWN * 10);
            if st.invite_last.len() >= MAX_SENDERS {
                return;
            }
        }
        st.invite_last.insert(sender_key, now);
        let st_ref = &mut *st;
        crate::util::baas::bounded_fifo_insert(
            &mut st_ref.invites,
            &mut st_ref.invite_order,
            invite.invite_id.clone(),
            invite,
            MAX_INVITES,
            false,
        );
        true
    };
    if stored {
        ws::broadcast_notification("PartyRpc.InviteReceivedV1Notification", notif);
    }
}

/// Called by the `Front::Pragma` pump when a `pragma.party` or `pragma.game` LAN lobby updates.
pub fn on_lan_lobby_updated(lobby: &Lobby) {
    if let Some(party) = PartyRec::from_lan_lobby(lobby) {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
        let is_current = st.current_party_id.as_deref() == Some(party.party_id.as_str());
        let st_ref = &mut *st;
        crate::util::baas::bounded_fifo_insert(
            &mut st_ref.parties,
            &mut st_ref.party_order,
            party.party_id.clone(),
            party.clone(),
            MAX_PARTIES,
            false,
        );
        drop(st);
        if is_current {
            broadcast_party_update(&party);
        }
    } else if let Some(game) = GameInstanceRec::from_lan_lobby(lobby) {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "pragma.multiplayer");
        let is_current = st.current_game_id.as_deref() == Some(game.game_instance_id.as_str());
        let st_ref = &mut *st;
        crate::util::baas::bounded_fifo_insert(
            &mut st_ref.games,
            &mut st_ref.game_order,
            game.game_instance_id.clone(),
            game.clone(),
            MAX_GAMES,
            false,
        );
        drop(st);
        if is_current {
            ws::broadcast_notification(
                "GameInstanceRpc.GameInstanceUpdateV1Notification",
                Json::obj(vec![("gameInstance", game.to_json())]),
            );
        }
    }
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
    if party.players.len() < MAX_PARTY_PLAYERS
        && !party.players.iter().any(|p| p.player_id == local_player_id)
    {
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
        st.insert_party(party.clone());
    }
    broadcast_party_update(&party);
    Some(party)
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

mod game_instance;
mod party;
use game_instance::{handle_game_instance_rpc, handle_matchmaking_rpc};
use party::handle_party_rpc;

#[cfg(test)]
mod tests;
