use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use peerparty_core::PeerId;

use crate::util::baas::bounded_fifo_insert;
use crate::util::encoding::{random_text, uuid};
use crate::util::json::Json;

use super::super::auth::now_u64;

pub(super) const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
pub(super) const MAX_LOBBIES: usize = 32;
pub(super) const MAX_LOBBY_MEMBERS: usize = 4;
pub(super) const MAX_BOTS: usize = 4;
pub(super) const SEARCH_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Clone, Debug)]
pub(super) struct LobbyMember {
    pub(super) account_id: String,
    pub(super) team_index: i32,
    pub(super) ready: bool,
    pub(super) loadout_locked: bool,
    pub(super) handicap: i32,
    pub(super) character_slug: String,
    pub(super) skin_slug: String,
    pub(super) is_bot: bool,
}

impl LobbyMember {
    pub(super) fn new(account_id: String, team_index: i32) -> Self {
        Self {
            account_id,
            team_index,
            ready: false,
            loadout_locked: false,
            handicap: 0,
            character_slug: String::new(),
            skin_slug: String::new(),
            is_bot: false,
        }
    }

    pub(super) fn to_json(&self) -> Json {
        Json::obj(vec![
            ("AccountId", Json::str(&self.account_id)),
            ("TeamIndex", Json::int(i64::from(self.team_index))),
            ("Ready", Json::Bool(self.ready)),
            ("LoadoutLocked", Json::Bool(self.loadout_locked)),
            ("Handicap", Json::int(i64::from(self.handicap))),
            ("CharacterSlug", Json::str(&self.character_slug)),
            ("SkinSlug", Json::str(&self.skin_slug)),
            ("IsBot", Json::Bool(self.is_bot)),
        ])
    }
}

#[derive(Clone, Debug)]
pub(super) struct HydraLobby {
    pub(super) lobby_id: String,
    pub(super) code: String,
    pub(super) leader_id: String,
    pub(super) is_custom: bool,
    pub(super) team_style: String,
    pub(super) game_mode: String,
    pub(super) ringouts: i32,
    pub(super) match_time_secs: i32,
    pub(super) enabled_maps: Vec<String>,
    pub(super) world_buffs: Vec<String>,
    pub(super) members: Vec<LobbyMember>,
    pub(super) lan_lobby_id: Option<String>,
    pub(super) match_id: Option<String>,
    pub(super) match_key: Option<String>,
    pub(super) server_host: Option<String>,
    pub(super) server_port: Option<u16>,
}

impl HydraLobby {
    pub(super) fn new_local(leader_id: String, is_custom: bool) -> Self {
        let lobby_id = uuid().replace('-', "");
        let code = random_text(6, CODE_ALPHABET);
        Self {
            lobby_id,
            code,
            leader_id: leader_id.clone(),
            is_custom,
            team_style: "1v1".to_string(),
            game_mode: "1v1".to_string(),
            ringouts: 3,
            match_time_secs: 420,
            enabled_maps: Vec::new(),
            world_buffs: Vec::new(),
            members: vec![LobbyMember::new(leader_id, 0)],
            lan_lobby_id: None,
            match_id: None,
            match_key: None,
            server_host: None,
            server_port: None,
        }
    }

    pub(super) fn to_document(&self) -> Json {
        let members_arr: Vec<Json> = self.members.iter().map(LobbyMember::to_json).collect();
        let teams: Vec<Json> = (0..2)
            .map(|t| {
                let ids: Vec<Json> = self
                    .members
                    .iter()
                    .filter(|m| m.team_index == t)
                    .map(|m| Json::str(&m.account_id))
                    .collect();
                Json::obj(vec![
                    ("TeamIndex", Json::int(i64::from(t))),
                    ("Players", Json::Arr(ids)),
                ])
            })
            .collect();
        let maps: Vec<Json> = self.enabled_maps.iter().map(Json::str).collect();
        let buffs: Vec<Json> = self.world_buffs.iter().map(Json::str).collect();
        Json::obj(vec![
            ("MatchID", Json::str(&self.lobby_id)),
            ("LobbyId", Json::str(&self.lobby_id)),
            ("Code", Json::str(&self.code)),
            ("LeaderID", Json::str(&self.leader_id)),
            ("IsCustomGame", Json::Bool(self.is_custom)),
            ("TeamStyle", Json::str(&self.team_style)),
            ("GameMode", Json::str(&self.game_mode)),
            ("Ringouts", Json::int(i64::from(self.ringouts))),
            ("MatchTime", Json::int(i64::from(self.match_time_secs))),
            ("EnabledMaps", Json::Arr(maps)),
            ("WorldBuffs", Json::Arr(buffs)),
            ("Players", Json::Arr(members_arr)),
            ("Teams", Json::Arr(teams)),
            ("UpdatedAt", Json::U64(now_u64())),
        ])
    }
}

#[derive(Default)]
pub(super) struct LobbyState {
    pub(super) lobbies: HashMap<String, HydraLobby>,
    pub(super) active_lobby_id: Option<String>,
    pub(super) active_ticket_id: Option<String>,
    pub(super) notified_matches: HashMap<String, bool>,
    pub(super) notified_order: VecDeque<String>,
    pub(super) invite_last: HashMap<PeerId, Instant>,
}

pub(super) fn insert_lobby_bounded(st: &mut LobbyState, rec: HydraLobby) {
    if st.lobbies.len() >= MAX_LOBBIES
        && !st.lobbies.contains_key(&rec.lobby_id)
        && let Some(evict) = st
            .lobbies
            .keys()
            .find(|k| st.active_lobby_id.as_deref() != Some(k.as_str()))
            .cloned()
    {
        st.lobbies.remove(&evict);
    }
    st.active_lobby_id = Some(rec.lobby_id.clone());
    st.lobbies.insert(rec.lobby_id.clone(), rec);
}

pub(super) fn mark_match_notified(st: &mut LobbyState, match_id: &str) -> bool {
    if st.notified_matches.contains_key(match_id) {
        return false;
    }
    bounded_fifo_insert(
        &mut st.notified_matches,
        &mut st.notified_order,
        match_id.to_string(),
        true,
        MAX_LOBBIES,
        false,
    );
    true
}

pub(super) fn ssc_ok(body: Json) -> (u16, Json) {
    (
        200,
        Json::obj(vec![
            ("body", body),
            ("metadata", Json::Null),
            ("return_code", Json::U64(0)),
        ]),
    )
}
