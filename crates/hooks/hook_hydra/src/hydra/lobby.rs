//! WB Games Hydra party lobbies, custom game lobbies, matchmaking queues,
//! `/ssc/invoke/*` dispatch, match launch notifications, and PeerParty LAN
//! lobby replication (`hydra.party`, `hydra.match`, `hydra:invite`).

use std::collections::{HashMap, VecDeque};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Lobby, PeerId, Permission, Query};

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::baas::bounded_fifo_insert;
use crate::util::encoding::{random_text, uuid};
use crate::util::json::Json;

use super::auth::now_u64;
use super::config::{account_id_of, local_identity, peer_from_account_id};
use super::{INVITE_SOCK, MATCH_NS, PARTY_NS, rollback, ws};

const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const MAX_LOBBIES: usize = 32;
const MAX_BOTS: usize = 4;
const SEARCH_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Clone, Debug)]
struct LobbyMember {
    account_id: String,
    team_index: i32,
    ready: bool,
    loadout_locked: bool,
    handicap: i32,
    character_slug: String,
    skin_slug: String,
    is_bot: bool,
}

impl LobbyMember {
    fn new(account_id: String, team_index: i32) -> Self {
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

    fn to_json(&self) -> Json {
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
struct HydraLobby {
    lobby_id: String,
    code: String,
    leader_id: String,
    is_custom: bool,
    team_style: String,
    game_mode: String,
    ringouts: i32,
    match_time_secs: i32,
    enabled_maps: Vec<String>,
    world_buffs: Vec<String>,
    members: Vec<LobbyMember>,
    lan_lobby_id: Option<String>,
    match_id: Option<String>,
    match_key: Option<String>,
    server_host: Option<String>,
    server_port: Option<u16>,
}

impl HydraLobby {
    fn new_local(leader_id: String, is_custom: bool) -> Self {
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

    fn to_document(&self) -> Json {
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
struct LobbyState {
    lobbies: HashMap<String, HydraLobby>,
    active_lobby_id: Option<String>,
    active_ticket_id: Option<String>,
    notified_matches: HashMap<String, bool>,
    notified_order: VecDeque<String>,
    invite_last: HashMap<PeerId, Instant>,
}

fn state() -> &'static Mutex<LobbyState> {
    static STATE: OnceLock<Mutex<LobbyState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("hydra.lobby", LobbyState::default()))
}

fn insert_lobby_bounded(st: &mut LobbyState, rec: HydraLobby) {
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

fn mark_match_notified(st: &mut LobbyState, match_id: &str) -> bool {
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

fn ssc_ok(body: Json) -> (u16, Json) {
    (
        200,
        Json::obj(vec![
            ("body", body),
            ("metadata", Json::Null),
            ("return_code", Json::U64(0)),
        ]),
    )
}

fn resolve_host_ip(host_peer: Option<PeerId>) -> String {
    if let Some(peer) = host_peer
        && let Some(lan) = crate::net::lan()
    {
        if peer == lan.me()
            && let Some(own_ip) = crate::net::vlan::own_virtual_ip()
        {
            return own_ip.to_string();
        }
        if let Some(ip) = lan.peer_ip(peer) {
            return ip.to_string();
        }
    }
    if let Some(own_ip) = crate::net::vlan::own_virtual_ip() {
        return own_ip.to_string();
    }
    "127.0.0.1".to_string()
}

use crate::util::baas::{attr_str, pub_attr};

fn publish_lan_lobby(rec: &HydraLobby, ns: &str) -> Option<String> {
    let lan = crate::net::lan_if_started()?;
    let mut attrs = vec![
        pub_attr("hydra_lobby_id", &rec.lobby_id),
        pub_attr("hydra_code", &rec.code),
        pub_attr("hydra_leader", &rec.leader_id),
        pub_attr("hydra_mode", &rec.game_mode),
        pub_attr("hydra_style", &rec.team_style),
        pub_attr("hydra_custom", if rec.is_custom { "1" } else { "0" }),
    ];
    if let Some(mid) = &rec.match_id {
        attrs.push(pub_attr("hydra_match_id", mid));
    }
    if let Some(mk) = &rec.match_key {
        attrs.push(pub_attr("hydra_match_key", mk));
    }
    if let Some(host) = &rec.server_host {
        attrs.push(pub_attr("hydra_server_host", host));
    }
    if let Some(port) = rec.server_port {
        attrs.push(pub_attr("hydra_server_port", &port.to_string()));
    }
    let mut lob = Lobby::new(ns);
    lob.id = rec.lobby_id.clone();
    lob.max_members = 4;
    lob.permission = Permission::Public;
    lob.attrs = attrs;
    if let Some(lan_id) = rec.lan_lobby_id.as_deref() {
        if lan.is_owner(lan_id)
            && let Err(e) = lan.update(lan_id, Some(&lob), &[], &[])
        {
            crate::log!("hydra lobby: lan.update failed for {lan_id}: {e:?}");
        }
        Some(lan_id.to_string())
    } else {
        lan.create_lobby(lob).ok().map(|created| created.id)
    }
}

/// Emits the Hydra Realtime WebSocket match-launch notification sequence to local clients.
fn broadcast_match_launch(
    match_id: &str,
    match_key: &str,
    host: &str,
    port: u16,
    template_id: &str,
    owner_id: &str,
) {
    let server_ready = Json::obj(vec![
        ("cmd", Json::str("GameServerReadyNotification")),
        ("template_id", Json::str(template_id)),
        (
            "payload",
            Json::obj(vec![
                ("MatchKey", Json::str(match_key)),
                ("MatchID", Json::str(match_id)),
                ("Port", Json::U64(u64::from(port))),
                ("IPAddress", Json::str(host)),
                ("template_id", Json::str(template_id)),
            ]),
        ),
    ]);
    ws::push_notification(&server_ready);

    let mm_complete = Json::obj(vec![
        ("cmd", Json::str("matchmaking-complete")),
        (
            "payload",
            Json::obj(vec![
                ("match_id", Json::str(match_id)),
                ("result", Json::str("success")),
            ]),
        ),
    ]);
    ws::push_notification(&mm_complete);

    let gameplay_cfg = Json::obj(vec![
        ("cmd", Json::str("OnGameplayConfigNotified")),
        (
            "payload",
            Json::obj(vec![
                ("MatchId", Json::str(match_id)),
                ("TemplateId", Json::str(template_id)),
            ]),
        ),
    ]);
    ws::push_notification(&gameplay_cfg);

    let perks_locked = Json::obj(vec![
        ("cmd", Json::str("PerksLockedNotification")),
        ("payload", Json::obj(vec![("MatchId", Json::str(match_id))])),
    ]);
    ws::push_notification(&perks_locked);

    let instance_ready = Json::obj(vec![
        ("cmd", Json::str("game-server-instance-ready")),
        (
            "payload",
            Json::obj(vec![(
                "game_server_instance",
                Json::obj(vec![
                    ("host", Json::str(host)),
                    ("port", Json::U64(u64::from(port))),
                    ("owner_id", Json::str(owner_id)),
                    ("id", Json::str(match_id)),
                    ("game_server_type_slug", Json::str("multiplay")),
                ]),
            )]),
        ),
    ]);
    ws::push_notification(&instance_ready);
}

/// Called by the `Front::Hydra` pump when a LAN lobby updates (e.g. host launched a match).
pub fn on_lan_lobby_updated(l: &Lobby) {
    if l.namespace != PARTY_NS && l.namespace != MATCH_NS {
        return;
    }
    let Some(lan) = crate::net::lan() else { return };
    if !l.members.iter().any(|m| m.id == lan.me()) {
        return;
    }
    let Some(match_id) = attr_str(l, "hydra_match_id") else {
        return;
    };
    let Some(match_key) = attr_str(l, "hydra_match_key") else {
        return;
    };
    let Some(port_s) = attr_str(l, "hydra_server_port") else {
        return;
    };
    let Ok(port) = port_s.parse::<u16>() else {
        return;
    };
    let host = attr_str(l, "hydra_server_host")
        .map(str::to_string)
        .unwrap_or_else(|| resolve_host_ip(Some(l.owner)));
    let owner_id = attr_str(l, "hydra_leader")
        .map(str::to_string)
        .unwrap_or_else(|| account_id_of(l.owner));
    let template_id = attr_str(l, "hydra_mode")
        .unwrap_or("1v1-retail")
        .to_string();

    let should_notify = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.lobby");
        mark_match_notified(&mut st, match_id)
    };
    if should_notify {
        broadcast_match_launch(match_id, match_key, &host, port, &template_id, &owner_id);
    }
}

/// Called by the `Front::Hydra` pump when an invite P2P packet arrives over `hydra:invite`.
pub fn on_invite_packet(from: PeerId, data: &[u8]) {
    const COOLDOWN: Duration = Duration::from_secs(2);
    const MAX_SENDERS: usize = 64;
    if from == PeerId([0u8; 16]) {
        return;
    }
    let Some(doc) = std::str::from_utf8(data).ok().and_then(Json::parse) else {
        return;
    };
    let lobby_id = doc.get_str("lobby_id").unwrap_or("");
    let code = doc.get_str("code").unwrap_or("");
    if lobby_id.is_empty() || lobby_id.len() > 64 || code.len() > 32 {
        return;
    }
    let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.lobby");
    let now = Instant::now();
    let recent = |p: &Instant| now.duration_since(*p) < COOLDOWN;
    if st.invite_last.get(&from).is_some_and(recent) {
        return;
    }
    if st.invite_last.len() >= MAX_SENDERS && !st.invite_last.contains_key(&from) {
        st.invite_last.retain(|_, p| recent(p));
        if st.invite_last.len() >= MAX_SENDERS {
            return;
        }
    }
    st.invite_last.insert(from, now);
    drop(st);
    let notif = Json::obj(vec![
        ("cmd", Json::str("PartyInviteNotification")),
        (
            "payload",
            Json::obj(vec![
                ("LobbyId", Json::str(lobby_id)),
                ("Code", Json::str(code)),
                ("SenderId", Json::str(account_id_of(from))),
            ]),
        ),
    ]);
    ws::push_notification(&notif);
}

fn find_remote_lobby(code_or_id: &str) -> Option<(Lobby, HydraLobby)> {
    let lan = crate::net::lan()?;
    for ns in [PARTY_NS, MATCH_NS] {
        let found = ws::search_lobbies(lan, Query::new(ns), SEARCH_TIMEOUT);
        for l in found {
            let lid = attr_str(&l, "hydra_lobby_id").unwrap_or_default();
            let code = attr_str(&l, "hydra_code").unwrap_or_default();
            if lid == code_or_id || (!code.is_empty() && code.eq_ignore_ascii_case(code_or_id)) {
                let leader = attr_str(&l, "hydra_leader")
                    .map(str::to_string)
                    .unwrap_or_else(|| account_id_of(l.owner));
                let mut hl =
                    HydraLobby::new_local(leader, attr_str(&l, "hydra_custom") == Some("1"));
                hl.lobby_id = lid.to_string();
                hl.code = code.to_string();
                hl.game_mode = attr_str(&l, "hydra_mode").unwrap_or("1v1").to_string();
                hl.team_style = attr_str(&l, "hydra_style").unwrap_or("1v1").to_string();
                hl.lan_lobby_id = Some(l.id.clone());
                hl.match_id = attr_str(&l, "hydra_match_id").map(str::to_string);
                hl.match_key = attr_str(&l, "hydra_match_key").map(str::to_string);
                hl.server_host = attr_str(&l, "hydra_server_host").map(str::to_string);
                hl.server_port = attr_str(&l, "hydra_server_port").and_then(|s| s.parse().ok());
                return Some((l, hl));
            }
        }
    }
    None
}

fn launch_lobby_match(lobby: &mut HydraLobby, template_id: &str) {
    let (_, my_id, _, _) = local_identity();
    let match_id = random_text(24, b"0123456789abcdef");
    let match_key = random_text(32, b"0123456789abcdef");
    let udp_port = rollback::port();
    if udp_port == 0 {
        crate::log!("hydra: rollback UDP server unavailable; skipping match launch");
        return;
    }
    let expected = (lobby.members.iter().filter(|m| !m.is_bot).count() as u8).clamp(1, 4);
    rollback::register_match(&match_id, expected, Some(&match_key));
    let host_ip = resolve_host_ip(crate::net::lan().map(|l| l.me()));

    lobby.match_id = Some(match_id.clone());
    lobby.match_key = Some(match_key.clone());
    lobby.server_host = Some(host_ip.clone());
    lobby.server_port = Some(udp_port);

    // Record the match as notified before publishing so the LAN event pump cannot
    // race ahead and emit a duplicate launch notification sequence.
    {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.lobby");
        mark_match_notified(&mut st, &match_id);
    }

    let ns = if lobby.is_custom { MATCH_NS } else { PARTY_NS };
    if let Some(lan_id) = publish_lan_lobby(lobby, ns) {
        lobby.lan_lobby_id = Some(lan_id);
    }

    broadcast_match_launch(
        &match_id,
        &match_key,
        &host_ip,
        udp_port,
        template_id,
        &my_id,
    );
}

/// Handles `/ssc/invoke/{verb}` endpoints.
pub fn handle_ssc(verb: &str, body: &Json) -> (u16, Json) {
    let (_, my_id, _, _) = local_identity();
    match verb {
        "create_party_lobby" | "create_custom_game_lobby" => {
            let is_custom = verb == "create_custom_game_lobby";
            let mut rec = HydraLobby::new_local(my_id, is_custom);
            if let Some(mode) = body
                .get_str("GameMode")
                .or_else(|| body.get_str("game_mode"))
            {
                rec.game_mode = mode.to_string();
            }
            let ns = if is_custom { MATCH_NS } else { PARTY_NS };
            rec.lan_lobby_id = publish_lan_lobby(&rec, ns);
            let doc = rec.to_document();
            let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.lobby");
            insert_lobby_bounded(&mut st, rec);
            ssc_ok(Json::obj(vec![("lobby", doc)]))
        }
        "join_party_lobby" | "join_custom_game_lobby" => {
            let target = body
                .get_str("LobbyId")
                .or_else(|| body.get_str("lobby_id"))
                .or_else(|| body.get_str("Code"))
                .or_else(|| body.get_str("code"))
                .unwrap_or("");
            let existing = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.lobby");
                let found_id = st.lobbies.iter().find_map(|(k, v)| {
                    if k == target || v.code.eq_ignore_ascii_case(target) {
                        Some(k.clone())
                    } else {
                        None
                    }
                });
                if let Some(fid) = found_id
                    && let Some(rec) = st.lobbies.get_mut(&fid)
                {
                    if !rec.members.iter().any(|m| m.account_id == my_id) {
                        let team = (rec.members.len() % 2) as i32;
                        rec.members.push(LobbyMember::new(my_id.clone(), team));
                    }
                    let doc = rec.to_document();
                    st.active_lobby_id = Some(fid);
                    Some(doc)
                } else {
                    None
                }
            };
            if let Some(doc) = existing {
                return ssc_ok(Json::obj(vec![("lobby", doc)]));
            }
            if let Some((lan_l, mut hl)) = find_remote_lobby(target) {
                if let Some(lan) = crate::net::lan() {
                    let _ = lan.join(&lan_l);
                }
                if !hl.members.iter().any(|m| m.account_id == my_id) {
                    hl.members.push(LobbyMember::new(my_id, 1));
                }
                let doc = hl.to_document();
                let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.lobby");
                insert_lobby_bounded(&mut st, hl);
                return ssc_ok(Json::obj(vec![("lobby", doc)]));
            }
            ssc_ok(Json::obj(vec![("ok", Json::Bool(true))]))
        }
        "leave_player_lobby" => {
            let lan_to_leave = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.lobby");
                let active = st.active_lobby_id.take();
                active
                    .and_then(|id| st.lobbies.remove(&id))
                    .and_then(|l| l.lan_lobby_id)
            };
            if let Some(lan_id) = lan_to_leave
                && let Some(lan) = crate::net::lan()
            {
                let _ = lan.leave(&lan_id);
            }
            ssc_ok(Json::obj(vec![("ok", Json::Bool(true))]))
        }
        "invite_to_player_lobby" => {
            let target_id = body
                .get_str("InviteeAccountId")
                .or_else(|| body.get_str("account_id"))
                .unwrap_or("");
            let info = {
                let st = lock_ordered(state(), LockLevel::SdkState, "hydra.lobby");
                st.active_lobby_id
                    .as_ref()
                    .and_then(|id| st.lobbies.get(id))
                    .map(|l| (l.lobby_id.clone(), l.code.clone()))
            };
            if let Some((lid, code)) = info
                && let Some(peer) = peer_from_account_id(target_id)
                && let Some(lan) = crate::net::lan()
            {
                let payload = Json::obj(vec![
                    ("lobby_id", Json::str(&lid)),
                    ("code", Json::str(&code)),
                ]);
                let _ = lan.send(
                    peer,
                    INVITE_SOCK,
                    0,
                    payload.to_string().as_bytes(),
                    peerparty_core::SendOpts::RELIABLE,
                );
            }
            ssc_ok(Json::obj(vec![("ok", Json::Bool(true))]))
        }
        "lock_lobby_loadout"
        | "set_ready_for_lobby"
        | "update_team_style_for_custom_game"
        | "update_int_setting_for_custom_game"
        | "set_game_mode_for_custom_game"
        | "set_enabled_maps_for_custom_game"
        | "set_player_handicap_for_custom_game"
        | "switch_custom_game_lobby_team"
        | "add_custom_game_bot"
        | "update_custom_game_bot_fighter"
        | "reset_custom_lobby_to_defaults"
        | "promote_to_lobby_leader"
        | "kick_from_lobby"
        | "set_world_buffs_for_custom_game" => {
            let republish_attr = matches!(
                verb,
                "set_game_mode_for_custom_game"
                    | "update_team_style_for_custom_game"
                    | "reset_custom_lobby_to_defaults"
            );
            let (doc, to_publish) = {
                let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.lobby");
                let active_id = st.active_lobby_id.clone();
                if let Some(id) = active_id
                    && let Some(l) = st.lobbies.get_mut(&id)
                {
                    apply_lobby_mutation(l, verb, &my_id, body);
                    let snap = if republish_attr && l.lan_lobby_id.is_some() {
                        Some(l.clone())
                    } else {
                        None
                    };
                    (Some(l.to_document()), snap)
                } else {
                    (None, None)
                }
            };
            if let Some(snap) = to_publish {
                let ns = if snap.is_custom { MATCH_NS } else { PARTY_NS };
                publish_lan_lobby(&snap, ns);
            }
            ssc_ok(Json::obj(vec![(
                "lobby",
                doc.unwrap_or_else(|| Json::obj(vec![])),
            )]))
        }
        "lobby_code" => {
            let code = {
                let st = lock_ordered(state(), LockLevel::SdkState, "hydra.lobby");
                st.active_lobby_id
                    .as_ref()
                    .and_then(|id| st.lobbies.get(id))
                    .map(|l| l.code.clone())
                    .unwrap_or_else(|| random_text(6, CODE_ALPHABET))
            };
            ssc_ok(Json::obj(vec![("code", Json::str(&code))]))
        }
        "start_custom_match" => {
            let mut rec_opt = {
                let st = lock_ordered(state(), LockLevel::SdkState, "hydra.lobby");
                st.active_lobby_id
                    .as_ref()
                    .and_then(|id| st.lobbies.get(id))
                    .cloned()
            };
            if let Some(ref mut rec) = rec_opt {
                let mode = rec.game_mode.clone();
                let lobby_id = rec.lobby_id.clone();
                launch_lobby_match(rec, &mode);
                let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.lobby");
                let doc = if let Some(cur) = st.lobbies.get_mut(&lobby_id) {
                    cur.match_id = rec.match_id.clone();
                    cur.match_key = rec.match_key.clone();
                    cur.server_host = rec.server_host.clone();
                    cur.server_port = rec.server_port;
                    if rec.lan_lobby_id.is_some() {
                        cur.lan_lobby_id = rec.lan_lobby_id.clone();
                    }
                    cur.to_document()
                } else {
                    rec.to_document()
                };
                return ssc_ok(Json::obj(vec![("lobby", doc)]));
            }
            let mut fresh = HydraLobby::new_local(my_id, true);
            launch_lobby_match(&mut fresh, "1v1-retail");
            let doc = fresh.to_document();
            let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.lobby");
            insert_lobby_bounded(&mut st, fresh);
            ssc_ok(Json::obj(vec![("lobby", doc)]))
        }
        "get_country_code" => ssc_ok(Json::obj(vec![("country_code", Json::str("US"))])),
        "get_item_slugs" => ssc_ok(Json::obj(vec![("slugs", Json::Arr(vec![]))])),
        "submit_end_of_match_stats" => ssc_ok(Json::obj(vec![("accepted", Json::Bool(true))])),
        _ => ssc_ok(Json::obj(vec![])),
    }
}

fn apply_lobby_mutation(l: &mut HydraLobby, verb: &str, my_id: &str, body: &Json) {
    match verb {
        "lock_lobby_loadout" => {
            if let Some(m) = l.members.iter_mut().find(|m| m.account_id == my_id) {
                m.loadout_locked = true;
                if let Some(c) = body
                    .get_str("CharacterSlug")
                    .or_else(|| body.get_str("character"))
                {
                    m.character_slug = c.to_string();
                }
                if let Some(s) = body.get_str("SkinSlug").or_else(|| body.get_str("skin")) {
                    m.skin_slug = s.to_string();
                }
            }
        }
        "set_ready_for_lobby" => {
            let ready = body
                .get_bool("Ready")
                .or_else(|| body.get_bool("ready"))
                .unwrap_or(true);
            if let Some(m) = l.members.iter_mut().find(|m| m.account_id == my_id) {
                m.ready = ready;
            }
        }
        "update_team_style_for_custom_game" => {
            if let Some(style) = body
                .get_str("TeamStyle")
                .or_else(|| body.get_str("team_style"))
            {
                l.team_style = style.to_string();
            }
        }
        "update_int_setting_for_custom_game" => {
            let key = body
                .get_str("Key")
                .or_else(|| body.get_str("key"))
                .unwrap_or("");
            let val = body
                .get_i32("Value")
                .or_else(|| body.get_i32("value"))
                .unwrap_or(0);
            if key.eq_ignore_ascii_case("ringouts") {
                l.ringouts = val.clamp(1, 99);
            } else if key.eq_ignore_ascii_case("match_time") || key.eq_ignore_ascii_case("time") {
                l.match_time_secs = val.clamp(60, 3600);
            }
        }
        "set_game_mode_for_custom_game" => {
            if let Some(mode) = body
                .get_str("GameMode")
                .or_else(|| body.get_str("game_mode"))
            {
                l.game_mode = mode.to_string();
            }
        }
        "set_enabled_maps_for_custom_game" => {
            l.enabled_maps = body
                .get("Maps")
                .as_arr()
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .take(64)
                .collect();
        }
        "set_player_handicap_for_custom_game" => {
            let target = body.get_str("AccountId").unwrap_or(my_id);
            let h = body.get_i32("Handicap").unwrap_or(0).clamp(0, 999);
            if let Some(m) = l.members.iter_mut().find(|m| m.account_id == target) {
                m.handicap = h;
            }
        }
        "switch_custom_game_lobby_team" => {
            let target = body.get_str("AccountId").unwrap_or(my_id);
            let team = body.get_i32("TeamIndex").unwrap_or(0).clamp(0, 3);
            if let Some(m) = l.members.iter_mut().find(|m| m.account_id == target) {
                m.team_index = team;
            }
        }
        "add_custom_game_bot" => {
            let bot_count = l.members.iter().filter(|m| m.is_bot).count();
            if bot_count < MAX_BOTS {
                let team = body.get_i32("TeamIndex").unwrap_or(1).clamp(0, 3);
                l.members.push(LobbyMember {
                    account_id: format!("bot-{}", bot_count + 1),
                    team_index: team,
                    ready: true,
                    loadout_locked: true,
                    handicap: 0,
                    character_slug: body
                        .get_str("CharacterSlug")
                        .unwrap_or("default")
                        .to_string(),
                    skin_slug: String::new(),
                    is_bot: true,
                });
            }
        }
        "update_custom_game_bot_fighter" => {
            let target = body
                .get_str("BotId")
                .or_else(|| body.get_str("AccountId"))
                .unwrap_or("");
            if let Some(m) = l
                .members
                .iter_mut()
                .find(|m| m.is_bot && m.account_id == target)
            {
                if let Some(c) = body.get_str("CharacterSlug") {
                    m.character_slug = c.to_string();
                }
                if let Some(s) = body.get_str("SkinSlug") {
                    m.skin_slug = s.to_string();
                }
            }
        }
        "reset_custom_lobby_to_defaults" => {
            l.team_style = "1v1".to_string();
            l.game_mode = "1v1".to_string();
            l.ringouts = 3;
            l.match_time_secs = 420;
            l.enabled_maps.clear();
            l.world_buffs.clear();
            l.members.retain(|m| !m.is_bot);
        }
        "promote_to_lobby_leader" => {
            if let Some(target) = body.get_str("AccountId")
                && l.members.iter().any(|m| m.account_id == target)
            {
                l.leader_id = target.to_string();
            }
        }
        "kick_from_lobby" => {
            if let Some(target) = body.get_str("AccountId")
                && target != l.leader_id
            {
                l.members.retain(|m| m.account_id != target);
            }
        }
        "set_world_buffs_for_custom_game" => {
            l.world_buffs = body
                .get("Buffs")
                .as_arr()
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .take(32)
                .collect();
        }
        _ => {}
    }
}

/// Handles `/matches/*` REST endpoints (matchmaking requests, cancel, lobby code lookup).
pub fn handle_matches(method: &str, path: &str, _body: &Json) -> (u16, Json) {
    let clean = path.split('?').next().unwrap_or(path);
    let (_, my_id, _, _) = local_identity();

    if clean.starts_with("/matches/matchmaking/request/") && clean.ends_with("/cancel") {
        lock_ordered(state(), LockLevel::SdkState, "hydra.lobby").active_ticket_id = None;
        return (200, Json::obj(vec![("state", Json::str("cancelled"))]));
    }

    if let Some(rest) = clean.strip_prefix("/matches/matchmaking/")
        && let Some(criteria) = rest.strip_suffix("/request")
    {
        let ticket_id = uuid().replace('-', "");
        {
            lock_ordered(state(), LockLevel::SdkState, "hydra.lobby").active_ticket_id =
                Some(ticket_id.clone());
        }
        // Join an existing LAN match for the same criteria if one is advertised, else host.
        if let Some(lan) = crate::net::lan() {
            let found = ws::search_lobbies(lan, Query::new(MATCH_NS), SEARCH_TIMEOUT);
            for l in found {
                if l.owner != lan.me()
                    && attr_str(&l, "hydra_mode") == Some(criteria)
                    && let Some(mid) = attr_str(&l, "hydra_match_id")
                    && let Some(mkey) = attr_str(&l, "hydra_match_key")
                    && let Some(port) =
                        attr_str(&l, "hydra_server_port").and_then(|s| s.parse().ok())
                {
                    let host = attr_str(&l, "hydra_server_host")
                        .map(str::to_string)
                        .unwrap_or_else(|| resolve_host_ip(Some(l.owner)));
                    let owner = attr_str(&l, "hydra_leader")
                        .map(str::to_string)
                        .unwrap_or_else(|| account_id_of(l.owner));
                    let _ = lan.join(&l);
                    {
                        let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.lobby");
                        mark_match_notified(&mut st, mid);
                    }
                    broadcast_match_launch(mid, mkey, &host, port, criteria, &owner);
                    return (
                        200,
                        Json::obj(vec![
                            ("id", Json::str(&ticket_id)),
                            ("state", Json::str("matched")),
                            ("match_id", Json::str(mid)),
                        ]),
                    );
                }
            }
        }
        let mut rec = HydraLobby::new_local(my_id, true);
        rec.game_mode = criteria.to_string();
        launch_lobby_match(&mut rec, criteria);
        let mid = rec.match_id.clone().unwrap_or_else(|| rec.lobby_id.clone());
        let mut st = lock_ordered(state(), LockLevel::SdkState, "hydra.lobby");
        insert_lobby_bounded(&mut st, rec);
        return (
            200,
            Json::obj(vec![
                ("id", Json::str(&ticket_id)),
                ("state", Json::str("matched")),
                ("match_id", Json::str(&mid)),
            ]),
        );
    }

    if let Some(code_or_id) = clean.strip_prefix("/matches/") {
        if method == "PUT" {
            return (
                200,
                Json::obj(vec![
                    ("id", Json::str(code_or_id)),
                    ("ok", Json::Bool(true)),
                ]),
            );
        }
        let local = {
            let st = lock_ordered(state(), LockLevel::SdkState, "hydra.lobby");
            st.lobbies
                .values()
                .find(|l| l.lobby_id == code_or_id || l.code.eq_ignore_ascii_case(code_or_id))
                .map(HydraLobby::to_document)
        };
        if let Some(doc) = local {
            return (200, doc);
        }
        if let Some((_, hl)) = find_remote_lobby(code_or_id) {
            return (200, hl.to_document());
        }
    }

    (200, Json::obj(vec![]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_and_mutates_custom_lobby_via_ssc() {
        let (code, created) = handle_ssc("create_custom_game_lobby", &Json::obj(vec![]));
        assert_eq!(code, 200);
        assert_eq!(created.get_u64("return_code"), Some(0));
        assert!(created.get("body").get("lobby").get_str("Code").is_some());

        let (code2, updated) = handle_ssc(
            "add_custom_game_bot",
            &Json::obj(vec![
                ("TeamIndex", Json::int(1)),
                ("CharacterSlug", Json::str("fighter_a")),
            ]),
        );
        assert_eq!(code2, 200);
        assert_eq!(
            updated
                .get("body")
                .get("lobby")
                .get("Players")
                .as_arr()
                .len(),
            2
        );
    }

    #[test]
    fn insert_lobby_bounded_caps_capacity() {
        let mut st = LobbyState::default();
        for i in 0..=MAX_LOBBIES + 4 {
            let mut l = HydraLobby::new_local(format!("acct-{i}"), true);
            l.lobby_id = format!("lobby-{i}");
            insert_lobby_bounded(&mut st, l);
        }
        assert_eq!(st.lobbies.len(), MAX_LOBBIES);
        assert!(st.active_lobby_id.is_some());
    }

    #[test]
    fn mark_match_notified_deduplicates_and_caps_capacity() {
        let mut st = LobbyState::default();
        assert!(mark_match_notified(&mut st, "match-0"));
        assert!(!mark_match_notified(&mut st, "match-0"));
        for i in 1..=MAX_LOBBIES + 4 {
            assert!(mark_match_notified(&mut st, &format!("match-{i}")));
        }
        assert_eq!(st.notified_matches.len(), MAX_LOBBIES);
    }
}
