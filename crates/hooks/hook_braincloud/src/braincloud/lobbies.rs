//! brainCloud lobbies, matchmaking, and RTT lobby lifecycle notifications over PeerParty LAN.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Lobby, PeerId, Permission, Query};

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::json::Json;

use super::auth::{
    REASON_BAD_REQUEST, REASON_NOT_FOUND, cx_id_of, err_response, local_cx_id, local_player_name,
    local_profile_id, now_ms, ok_response, profile_id_of, truncate_utf8,
};
use super::{LOBBY_NS, SIGNAL_SOCK, ws};

const MAX_LOBBIES: usize = 64;
const MAX_MEMBERS_PER_LOBBY: usize = 64;
const MAX_SIGNAL_BYTES: usize = 64 * 1024;
const SEARCH_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Clone)]
struct LobbyMember {
    profile_id: String,
    cx_id: String,
    name: String,
    team: String,
    is_ready: bool,
    extra: Json,
}

#[derive(Clone)]
struct LobbyRecord {
    lobby_id: String,
    lan_id: Option<String>,
    lobby_type: String,
    app_id: String,
    owner_cx_id: String,
    owner_profile_id: String,
    rating: i64,
    max_members: usize,
    is_open: bool,
    state: String,
    settings: Json,
    connect_host: String,
    connect_port: u16,
    passcode: String,
    members: Vec<LobbyMember>,
    created_at: i64,
}

#[derive(Default)]
struct LobbiesState {
    lobbies: HashMap<String, LobbyRecord>,
}

fn state() -> &'static Mutex<LobbiesState> {
    static STATE: OnceLock<Mutex<LobbiesState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new("braincloud.lobbies", LobbiesState::default()))
}

fn next_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

use crate::util::baas::{attr_str, pub_attr};

fn member_to_json(m: &LobbyMember) -> Json {
    Json::obj(vec![
        ("profileId", Json::str(&m.profile_id)),
        ("cxId", Json::str(&m.cx_id)),
        ("name", Json::str(&m.name)),
        ("pic", Json::Null),
        ("team", Json::str(&m.team)),
        ("isReady", Json::Bool(m.is_ready)),
        ("extra", m.extra.clone()),
    ])
}

fn lobby_to_json(rec: &LobbyRecord) -> Json {
    let members: Vec<Json> = rec.members.iter().map(member_to_json).collect();
    Json::obj(vec![
        ("id", Json::str(&rec.lobby_id)),
        ("lobbyId", Json::str(&rec.lobby_id)),
        ("lobbyType", Json::str(&rec.lobby_type)),
        ("appId", Json::str(&rec.app_id)),
        ("ownerCxId", Json::str(&rec.owner_cx_id)),
        ("ownerProfileId", Json::str(&rec.owner_profile_id)),
        ("rating", Json::int(rec.rating)),
        ("num", Json::int(rec.members.len() as i64)),
        ("max", Json::int(rec.max_members as i64)),
        ("isOpen", Json::Bool(rec.is_open)),
        ("state", Json::str(&rec.state)),
        ("settings", rec.settings.clone()),
        ("members", Json::Arr(members)),
        ("createdAt", Json::int(rec.created_at)),
        (
            "connectData",
            Json::obj(vec![
                ("address", Json::str(&rec.connect_host)),
                (
                    "ports",
                    Json::obj(vec![
                        ("ws", Json::int(rec.connect_port as i64)),
                        ("tcp", Json::int(rec.connect_port as i64)),
                        ("udp", Json::int(rec.connect_port as i64)),
                    ]),
                ),
            ]),
        ),
        ("passcode", Json::str(&rec.passcode)),
    ])
}

fn lobby_from_lan(l: &Lobby) -> Option<LobbyRecord> {
    if l.namespace != LOBBY_NS {
        return None;
    }
    let lobby_id = attr_str(l, "bc_lobby_id").unwrap_or(&l.id).to_string();
    let lobby_type = attr_str(l, "bc_lobby_type")
        .unwrap_or("default")
        .to_string();
    let app_id = attr_str(l, "bc_app_id").unwrap_or("00000").to_string();
    let owner_cx_id = attr_str(l, "bc_owner_cx").unwrap_or("").to_string();
    let owner_profile_id = attr_str(l, "bc_owner_pid").unwrap_or("").to_string();
    let rating = attr_str(l, "bc_rating")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    let is_open = attr_str(l, "bc_open") != Some("false");
    let state_str = attr_str(l, "bc_state").unwrap_or("ready").to_string();
    let settings = attr_str(l, "bc_settings")
        .and_then(Json::parse)
        .unwrap_or_else(|| Json::obj(vec![]));
    let connect_host = attr_str(l, "bc_host").unwrap_or("127.0.0.1").to_string();
    let connect_port = attr_str(l, "bc_port")
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(7777);
    let passcode = attr_str(l, "bc_passcode").unwrap_or("local").to_string();
    let members: Vec<LobbyMember> = attr_str(l, "bc_members")
        .and_then(Json::parse)
        .map(|j| {
            j.as_arr()
                .iter()
                .take(MAX_MEMBERS_PER_LOBBY)
                .map(|m| LobbyMember {
                    profile_id: m.get_str("profileId").unwrap_or("").to_string(),
                    cx_id: m.get_str("cxId").unwrap_or("").to_string(),
                    name: m.get_str("name").unwrap_or("Player").to_string(),
                    team: m.get_str("team").unwrap_or("all").to_string(),
                    is_ready: m.get("isReady").as_bool().unwrap_or(false),
                    extra: m.get("extra").clone(),
                })
                .collect()
        })
        .unwrap_or_default();

    Some(LobbyRecord {
        lobby_id,
        lan_id: Some(l.id.clone()),
        lobby_type,
        app_id,
        owner_cx_id,
        owner_profile_id,
        rating,
        max_members: (l.max_members as usize).clamp(1, MAX_MEMBERS_PER_LOBBY),
        is_open,
        state: state_str,
        settings,
        connect_host,
        connect_port,
        passcode,
        members,
        created_at: now_ms(),
    })
}

fn build_lan_lobby(rec: &LobbyRecord) -> Lobby {
    let members_json = Json::Arr(rec.members.iter().map(member_to_json).collect()).to_string();
    let mut lob = Lobby::new(LOBBY_NS);
    lob.id = rec.lan_id.clone().unwrap_or_else(|| rec.lobby_id.clone());
    lob.max_members = rec.max_members.min(MAX_MEMBERS_PER_LOBBY) as u32;
    lob.permission = if rec.is_open {
        Permission::Public
    } else {
        Permission::InviteOnly
    };
    lob.attrs = vec![
        pub_attr("bc_lobby_id", &rec.lobby_id),
        pub_attr("bc_lobby_type", &rec.lobby_type),
        pub_attr("bc_app_id", &rec.app_id),
        pub_attr("bc_owner_cx", &rec.owner_cx_id),
        pub_attr("bc_owner_pid", &rec.owner_profile_id),
        pub_attr("bc_rating", &rec.rating.to_string()),
        pub_attr("bc_open", if rec.is_open { "true" } else { "false" }),
        pub_attr("bc_state", &rec.state),
        pub_attr("bc_settings", &rec.settings.to_string()),
        pub_attr("bc_host", &rec.connect_host),
        pub_attr("bc_port", &rec.connect_port.to_string()),
        pub_attr("bc_passcode", &rec.passcode),
        pub_attr("bc_members", &members_json),
    ];
    lob
}

/// Searches PeerParty LAN lobbies outside the `braincloud.lobbies` mutex so we never
/// violate `LockLevel::SdkState` ordering against `braincloud.ws`.
fn fetch_remote_lobbies() -> Vec<LobbyRecord> {
    let Some(lan) = crate::net::lan_if_started() else {
        return Vec::new();
    };
    let sid = lan.search(Query::new(LOBBY_NS));
    let waiter = ws::register_search_waiter(sid);
    let results = waiter.recv_timeout(SEARCH_TIMEOUT).unwrap_or_default();
    results.iter().filter_map(lobby_from_lan).collect()
}

fn merge_remote_lobbies(st: &mut LobbiesState, remote: Vec<LobbyRecord>) {
    for rec in remote {
        if st.lobbies.contains_key(&rec.lobby_id) {
            continue;
        }
        if st.lobbies.len() >= MAX_LOBBIES {
            break;
        }
        st.lobbies.insert(rec.lobby_id.clone(), rec);
    }
}

use super::errors::LobbySyncError;

fn publish_lobby_to_lan(rec: &LobbyRecord) -> Result<Option<String>, LobbySyncError> {
    let Some(lan) = crate::net::lan_if_started() else {
        return Ok(None);
    };
    let lob = build_lan_lobby(rec);
    if let Some(ref lan_id) = rec.lan_id {
        if lan.is_owner(lan_id)
            && let Err(err) = lan.update(lan_id, Some(&lob), &[], &[])
        {
            crate::log!("braincloud lobbies: lan.update({lan_id}) failed: {err:?}");
            return Err(LobbySyncError::Update(format!("{err:?}")));
        }
        return Ok(Some(lan_id.clone()));
    }
    lan.create_lobby(lob)
        .map(|created| Some(created.id))
        .map_err(|err| {
            crate::log!("braincloud lobbies: lan.create_lobby failed: {err:?}");
            LobbySyncError::Create(format!("{err:?}"))
        })
}

fn push_lobby_rtt(operation: &str, rec: &LobbyRecord) {
    ws::broadcast_rtt(
        "lobby",
        operation,
        Json::obj(vec![
            ("lobbyId", Json::str(&rec.lobby_id)),
            ("lobby", lobby_to_json(rec)),
        ]),
    );
}

/// Called by the `Front::BrainCloud` pump when a PeerParty LAN lobby updates.
pub fn on_lan_lobby_updated(lobby: &Lobby) {
    let Some(rec) = lobby_from_lan(lobby) else {
        return;
    };
    let merged = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.lobbies");
        if st.lobbies.len() >= MAX_LOBBIES && !st.lobbies.contains_key(&rec.lobby_id) {
            return;
        }
        st.lobbies.insert(rec.lobby_id.clone(), rec.clone());
        rec
    };
    push_lobby_rtt("MEMBER_UPDATE", &merged);
}

/// Called by the `Front::BrainCloud` pump when a LAN lobby signal arrives on `SIGNAL_SOCK`.
pub fn on_lan_signal(peer: PeerId, bytes: &[u8]) {
    if bytes.len() > MAX_SIGNAL_BYTES {
        return;
    }
    let Some(lan) = crate::net::lan_if_started() else {
        return;
    };
    if !lan.peers().iter().any(|(p, _)| *p == peer) {
        return;
    }
    let Ok(text) = std::str::from_utf8(bytes) else {
        return;
    };
    let Some(mut payload) = Json::parse(text) else {
        return;
    };
    let verified_pid = profile_id_of(peer);
    let Some(lobby_id) = payload.get_str("lobbyId").filter(|s| !s.is_empty()) else {
        return;
    };
    {
        let st = lock_ordered(state(), LockLevel::SdkState, "braincloud.lobbies");
        let Some(rec) = st.lobbies.get(lobby_id) else {
            return;
        };
        if rec.owner_profile_id != verified_pid
            && !rec.members.iter().any(|m| m.profile_id == verified_pid)
        {
            return;
        }
    }
    let verified_from = Json::obj(vec![
        ("profileId", Json::str(verified_pid)),
        ("cxId", Json::str(cx_id_of(peer))),
        (
            "name",
            Json::str(lan.peer_name(peer).unwrap_or_else(|| "Peer".to_string())),
        ),
    ]);
    if let Json::Obj(fields) = &mut payload {
        fields.retain(|(k, _)| k != "from");
        fields.push(("from".to_string(), verified_from));
    } else {
        return;
    }
    ws::broadcast_rtt("lobby", "SIGNAL", payload);
}

fn local_member_from_data(data: &Json) -> LobbyMember {
    let team = truncate_utf8(
        data.get_str("teamCode")
            .or_else(|| data.get_str("team"))
            .unwrap_or("all"),
        64,
    )
    .to_string();
    let is_ready = data.get("isReady").as_bool().unwrap_or(false);
    let extra = match data.get("extraJson") {
        Json::Null => Json::obj(vec![]),
        other => other.clone(),
    };
    LobbyMember {
        profile_id: local_profile_id(),
        cx_id: local_cx_id(),
        name: local_player_name(),
        team,
        is_ready,
        extra,
    }
}

/// Dispatches brainCloud `lobby` service operations.
pub fn handle_message(operation: &str, data: &Json, game_id: &str, host: &str) -> Json {
    let op = operation.trim().to_ascii_uppercase();
    match op.as_str() {
        "FIND_OR_CREATE_LOBBY" | "FIND_OR_CREATE_LOBBY_WITH_PING_DATA" => {
            handle_find_or_create(data, game_id, true)
        }
        "FIND_LOBBY" | "FIND_LOBBY_WITH_PING_DATA" => handle_find_or_create(data, game_id, false),
        "CREATE_LOBBY" | "CREATE_LOBBY_WITH_PING_DATA" | "CREATE_LOBBY_WITH_CONFIG" => {
            handle_create(data, game_id)
        }
        "JOIN_LOBBY" | "JOIN_LOBBY_WITH_PING_DATA" => handle_join(data),
        "LEAVE_LOBBY" => handle_leave(data),
        "GET_LOBBY_DATA" => handle_get_lobby_data(data),
        "GET_LOBBY_INSTANCES" | "GET_LOBBY_INSTANCES_WITH_PING_DATA" => handle_get_instances(data),
        "UPDATE_READY" => handle_update_ready(data),
        "UPDATE_SETTINGS" => handle_update_settings(data),
        "SWITCH_TEAM" => handle_switch_team(data),
        "SEND_SIGNAL" => handle_send_signal(data),
        "CANCEL_FIND_REQUEST" => {
            ws::broadcast_rtt(
                "lobby",
                "DISBANDED",
                Json::obj(vec![(
                    "reason",
                    Json::obj(vec![
                        ("code", Json::int(0)),
                        ("desc", Json::str("cancelled")),
                    ]),
                )]),
            );
            ok_response(Json::obj(vec![]))
        }
        "GET_REGIONS_FOR_LOBBIES" | "PING_REGIONS" => {
            let clean_host = super::config::normalize_host(host);
            let target = if clean_host.is_empty() {
                "127.0.0.1".to_string()
            } else {
                clean_host
            };
            ok_response(Json::obj(vec![
                (
                    "regionPingData",
                    Json::obj(vec![("local-lan", Json::int(1))]),
                ),
                (
                    "regions",
                    Json::obj(vec![(
                        "local-lan",
                        Json::obj(vec![
                            ("type", Json::str("PING")),
                            ("target", Json::str(&target)),
                        ]),
                    )]),
                ),
            ]))
        }
        _ => err_response(404, REASON_NOT_FOUND, "unsupported lobby operation"),
    }
}

fn join_or_publish_lobby(rec: &LobbyRecord) -> Result<Option<String>, LobbySyncError> {
    if let Some(ref lan_id) = rec.lan_id
        && let Some(lan) = crate::net::lan_if_started()
        && !lan.is_owner(lan_id)
    {
        if lan.lobby(lan_id).is_some() {
            return Ok(Some(lan_id.clone()));
        }
        return match lan.join_by_id(LOBBY_NS, lan_id) {
            Ok(()) | Err(peerparty_core::LobbyError::AlreadyIn) => Ok(Some(lan_id.clone())),
            Err(e) => Err(LobbySyncError::Join(format!("{e:?}"))),
        };
    }
    publish_lobby_to_lan(rec)
}

fn handle_find_or_create(data: &Json, game_id: &str, allow_create: bool) -> Json {
    let remote = fetch_remote_lobbies();
    let lobby_type = truncate_utf8(data.get_str("lobbyType").unwrap_or("default"), 128).to_string();
    let member = local_member_from_data(data);

    let existing = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.lobbies");
        merge_remote_lobbies(&mut st, remote);
        let found_id = st
            .lobbies
            .values()
            .find(|l| {
                l.is_open
                    && (lobby_type.is_empty() || l.lobby_type == lobby_type)
                    && (l.members.len() < l.max_members
                        || l.members.iter().any(|m| m.profile_id == member.profile_id))
            })
            .map(|l| l.lobby_id.clone());

        if let Some(lid) = found_id
            && let Some(rec) = st.lobbies.get_mut(&lid)
        {
            let prev = rec.clone();
            if !rec
                .members
                .iter()
                .any(|m| m.profile_id == member.profile_id)
            {
                rec.members.push(member);
            }
            Some((prev, rec.clone()))
        } else {
            None
        }
    };

    if let Some((prev, rec)) = existing {
        if let Err(err) = join_or_publish_lobby(&rec) {
            lock_ordered(state(), LockLevel::SdkState, "braincloud.lobbies")
                .lobbies
                .insert(rec.lobby_id.clone(), prev);
            return err_response(500, REASON_BAD_REQUEST, &err.to_string());
        }
        push_lobby_rtt("MEMBER_JOIN", &rec);
        push_lobby_rtt("ROOM_ASSIGNED", &rec);
        push_lobby_rtt("ROOM_READY", &rec);
        return ok_response(Json::obj(vec![
            ("entryId", Json::str(&rec.lobby_id)),
            ("lobbyId", Json::str(&rec.lobby_id)),
            ("lobby", lobby_to_json(&rec)),
        ]));
    }

    if !allow_create {
        return err_response(404, REASON_NOT_FOUND, "no matching lobby found");
    }
    handle_create(data, game_id)
}

fn handle_create(data: &Json, game_id: &str) -> Json {
    let lobby_type = truncate_utf8(data.get_str("lobbyType").unwrap_or("default"), 128).to_string();
    if lock_ordered(state(), LockLevel::SdkState, "braincloud.lobbies")
        .lobbies
        .len()
        >= MAX_LOBBIES
    {
        return err_response(400, REASON_BAD_REQUEST, "lobby limit reached");
    }

    let rating = data.get("rating").as_i64().unwrap_or(0);
    let is_open = data.get("isOpen").as_bool().unwrap_or(true);
    let is_ready = data.get("isReady").as_bool().unwrap_or(true);
    let max_members = data
        .get("maxMembers")
        .as_i64()
        .unwrap_or(8)
        .clamp(1, MAX_MEMBERS_PER_LOBBY as i64) as usize;
    let settings = match data.get("settings") {
        Json::Null => Json::obj(vec![]),
        other => other.clone(),
    };
    let member = local_member_from_data(data);
    let lobby_id = format!(
        "bc-lobby-{}-{}",
        super::auth::peer_hex(super::auth::local_peer_id()),
        next_id()
    );

    let mut rec = LobbyRecord {
        lobby_id: lobby_id.clone(),
        lan_id: None,
        lobby_type,
        app_id: if game_id.is_empty() {
            "00000".to_string()
        } else {
            game_id.to_string()
        },
        owner_cx_id: member.cx_id.clone(),
        owner_profile_id: member.profile_id.clone(),
        rating,
        max_members,
        is_open,
        state: if is_ready { "ready" } else { "setup" }.to_string(),
        settings,
        connect_host: "127.0.0.1".to_string(),
        connect_port: 7777,
        passcode: format!("bc-pass-{}", next_id()),
        members: vec![member],
        created_at: now_ms(),
    };

    let inserted = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.lobbies");
        if st.lobbies.len() >= MAX_LOBBIES {
            false
        } else {
            st.lobbies.insert(lobby_id.clone(), rec.clone());
            true
        }
    };
    if !inserted {
        return err_response(400, REASON_BAD_REQUEST, "lobby limit reached");
    }

    match publish_lobby_to_lan(&rec) {
        Ok(Some(lan_id)) => {
            rec.lan_id = Some(lan_id.clone());
            let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.lobbies");
            if let Some(stored) = st.lobbies.get_mut(&lobby_id) {
                stored.lan_id = Some(lan_id);
            }
        }
        Ok(None) => {}
        Err(err) => {
            lock_ordered(state(), LockLevel::SdkState, "braincloud.lobbies")
                .lobbies
                .remove(&lobby_id);
            return err_response(500, REASON_BAD_REQUEST, &err.to_string());
        }
    }

    push_lobby_rtt("MEMBER_JOIN", &rec);
    push_lobby_rtt("ROOM_ASSIGNED", &rec);
    push_lobby_rtt("ROOM_READY", &rec);

    ok_response(Json::obj(vec![
        ("entryId", Json::str(&rec.lobby_id)),
        ("lobbyId", Json::str(&rec.lobby_id)),
        ("lobby", lobby_to_json(&rec)),
    ]))
}

fn handle_join(data: &Json) -> Json {
    let remote = fetch_remote_lobbies();
    let lobby_id = data.get_str("lobbyId").unwrap_or("");
    let member = local_member_from_data(data);

    let (prev, joined) = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.lobbies");
        merge_remote_lobbies(&mut st, remote);
        let Some(rec) = st.lobbies.get_mut(lobby_id) else {
            return err_response(404, REASON_NOT_FOUND, "lobby not found");
        };
        let prev = rec.clone();
        if !rec
            .members
            .iter()
            .any(|m| m.profile_id == member.profile_id)
        {
            if !rec.is_open {
                return err_response(403, REASON_BAD_REQUEST, "lobby is closed");
            }
            if rec.members.len() >= rec.max_members {
                return err_response(400, REASON_BAD_REQUEST, "lobby is full");
            }
            rec.members.push(member);
        }
        (prev, rec.clone())
    };

    if let Err(err) = join_or_publish_lobby(&joined) {
        lock_ordered(state(), LockLevel::SdkState, "braincloud.lobbies")
            .lobbies
            .insert(joined.lobby_id.clone(), prev);
        return err_response(500, REASON_BAD_REQUEST, &err.to_string());
    }
    push_lobby_rtt("MEMBER_JOIN", &joined);
    push_lobby_rtt("ROOM_ASSIGNED", &joined);
    push_lobby_rtt("ROOM_READY", &joined);

    ok_response(Json::obj(vec![
        ("lobbyId", Json::str(&joined.lobby_id)),
        ("lobby", lobby_to_json(&joined)),
    ]))
}

fn handle_leave(data: &Json) -> Json {
    let lobby_id = data.get_str("lobbyId").unwrap_or("");
    let self_pid = local_profile_id();

    let (lan_id_to_leave, was_owner, updated_rec) = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.lobbies");
        let Some(rec) = st.lobbies.get_mut(lobby_id) else {
            return ok_response(Json::obj(vec![]));
        };
        let was_owner = rec.owner_profile_id == self_pid;
        rec.members.retain(|m| m.profile_id != self_pid);
        if rec.members.is_empty() {
            let lan_id = rec.lan_id.clone();
            st.lobbies.remove(lobby_id);
            (lan_id, was_owner, None)
        } else {
            if was_owner && let Some(next_owner) = rec.members.first() {
                rec.owner_profile_id = next_owner.profile_id.clone();
                rec.owner_cx_id = next_owner.cx_id.clone();
            }
            (rec.lan_id.clone(), was_owner, Some(rec.clone()))
        }
    };

    if let Some(rec) = updated_rec {
        if let Some(ref lan_id) = lan_id_to_leave
            && let Some(lan) = crate::net::lan_if_started()
        {
            if was_owner {
                let _ = publish_lobby_to_lan(&rec);
                let _ = lan.leave(lan_id);
            } else if !lan.is_owner(lan_id) {
                let _ = lan.leave(lan_id);
            } else {
                let _ = publish_lobby_to_lan(&rec);
            }
        }
        push_lobby_rtt("MEMBER_LEFT", &rec);
    } else {
        if let Some(lan_id) = lan_id_to_leave
            && let Some(lan) = crate::net::lan_if_started()
        {
            let _ = lan.leave(&lan_id);
        }
        ws::broadcast_rtt(
            "lobby",
            "DISBANDED",
            Json::obj(vec![
                ("lobbyId", Json::str(lobby_id)),
                (
                    "reason",
                    Json::obj(vec![("code", Json::int(0)), ("desc", Json::str("empty"))]),
                ),
            ]),
        );
    }
    ok_response(Json::obj(vec![]))
}

fn handle_get_lobby_data(data: &Json) -> Json {
    let remote = fetch_remote_lobbies();
    let lobby_id = data.get_str("lobbyId").unwrap_or("");
    let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.lobbies");
    merge_remote_lobbies(&mut st, remote);
    if let Some(rec) = st.lobbies.get(lobby_id) {
        ok_response(lobby_to_json(rec))
    } else {
        err_response(404, REASON_NOT_FOUND, "lobby not found")
    }
}

fn handle_get_instances(data: &Json) -> Json {
    let remote = fetch_remote_lobbies();
    let lobby_type = data.get_str("lobbyType").unwrap_or("");
    let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.lobbies");
    merge_remote_lobbies(&mut st, remote);
    let list: Vec<Json> = st
        .lobbies
        .values()
        .filter(|l| lobby_type.is_empty() || l.lobby_type == lobby_type)
        .map(lobby_to_json)
        .collect();
    ok_response(Json::obj(vec![
        ("lobbies", Json::Arr(list)),
        ("moreBefore", Json::Bool(false)),
        ("moreAfter", Json::Bool(false)),
    ]))
}

fn handle_update_ready(data: &Json) -> Json {
    let lobby_id = data.get_str("lobbyId").unwrap_or("");
    let is_ready = data.get("isReady").as_bool().unwrap_or(true);
    let self_pid = local_profile_id();

    let (prev, updated) = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.lobbies");
        let Some(rec) = st.lobbies.get_mut(lobby_id) else {
            return err_response(404, REASON_NOT_FOUND, "lobby not found");
        };
        let prev = rec.clone();
        let Some(m) = rec.members.iter_mut().find(|m| m.profile_id == self_pid) else {
            return err_response(403, REASON_BAD_REQUEST, "not a member of this lobby");
        };
        m.is_ready = is_ready;
        if !matches!(data.get("extraJson"), Json::Null) {
            m.extra = data.get("extraJson").clone();
        }
        (prev, rec.clone())
    };
    if let Err(err) = publish_lobby_to_lan(&updated) {
        lock_ordered(state(), LockLevel::SdkState, "braincloud.lobbies")
            .lobbies
            .insert(updated.lobby_id.clone(), prev);
        return err_response(500, REASON_BAD_REQUEST, &err.to_string());
    }
    push_lobby_rtt("MEMBER_UPDATE", &updated);
    if updated.members.iter().all(|m| m.is_ready) {
        push_lobby_rtt("ROOM_READY", &updated);
    }
    ok_response(Json::obj(vec![]))
}

fn handle_update_settings(data: &Json) -> Json {
    let lobby_id = data.get_str("lobbyId").unwrap_or("");
    let self_pid = local_profile_id();
    let (prev, updated) = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.lobbies");
        let Some(rec) = st.lobbies.get_mut(lobby_id) else {
            return err_response(404, REASON_NOT_FOUND, "lobby not found");
        };
        if rec.owner_profile_id != self_pid {
            return err_response(
                403,
                REASON_BAD_REQUEST,
                "only lobby owner can update settings",
            );
        }
        let prev = rec.clone();
        rec.settings = data.get("settings").clone();
        (prev, rec.clone())
    };
    if let Err(err) = publish_lobby_to_lan(&updated) {
        lock_ordered(state(), LockLevel::SdkState, "braincloud.lobbies")
            .lobbies
            .insert(updated.lobby_id.clone(), prev);
        return err_response(500, REASON_BAD_REQUEST, &err.to_string());
    }
    push_lobby_rtt("SETTINGS_UPDATE", &updated);
    ok_response(Json::obj(vec![]))
}

fn handle_switch_team(data: &Json) -> Json {
    let lobby_id = data.get_str("lobbyId").unwrap_or("");
    let to_team = truncate_utf8(data.get_str("toTeamCode").unwrap_or("all"), 64).to_string();
    let self_pid = local_profile_id();
    let (prev, updated) = {
        let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.lobbies");
        let Some(rec) = st.lobbies.get_mut(lobby_id) else {
            return err_response(404, REASON_NOT_FOUND, "lobby not found");
        };
        let prev = rec.clone();
        let Some(m) = rec.members.iter_mut().find(|m| m.profile_id == self_pid) else {
            return err_response(403, REASON_BAD_REQUEST, "not a member of this lobby");
        };
        m.team = to_team;
        (prev, rec.clone())
    };
    if let Err(err) = publish_lobby_to_lan(&updated) {
        lock_ordered(state(), LockLevel::SdkState, "braincloud.lobbies")
            .lobbies
            .insert(updated.lobby_id.clone(), prev);
        return err_response(500, REASON_BAD_REQUEST, &err.to_string());
    }
    push_lobby_rtt("MEMBER_UPDATE", &updated);
    ok_response(Json::obj(vec![]))
}

fn handle_send_signal(data: &Json) -> Json {
    let lobby_id = data.get_str("lobbyId").unwrap_or("");
    let self_pid = local_profile_id();
    let member_pids: Vec<String> = {
        let st = lock_ordered(state(), LockLevel::SdkState, "braincloud.lobbies");
        let Some(rec) = st.lobbies.get(lobby_id) else {
            return err_response(404, REASON_NOT_FOUND, "lobby not found");
        };
        if !rec.members.iter().any(|m| m.profile_id == self_pid) {
            return err_response(403, REASON_BAD_REQUEST, "not a member of this lobby");
        }
        let mut pids: Vec<String> = rec.members.iter().map(|m| m.profile_id.clone()).collect();
        if !rec.owner_profile_id.is_empty() && !pids.iter().any(|p| p == &rec.owner_profile_id) {
            pids.push(rec.owner_profile_id.clone());
        }
        pids
    };
    let signal_data = data.get("signalData").clone();
    let payload = Json::obj(vec![
        ("lobbyId", Json::str(lobby_id)),
        (
            "from",
            Json::obj(vec![
                ("profileId", Json::str(self_pid)),
                ("cxId", Json::str(local_cx_id())),
                ("name", Json::str(local_player_name())),
            ]),
        ),
        ("signalData", signal_data),
    ]);
    let raw = payload.to_string();
    if raw.len() > MAX_SIGNAL_BYTES {
        return err_response(400, REASON_BAD_REQUEST, "signal payload too large");
    }
    ws::broadcast_rtt("lobby", "SIGNAL", payload);
    if let Some(lan) = crate::net::lan_if_started() {
        let self_id = lan.me();
        for (peer_id, _) in lan.peers() {
            if peer_id == self_id {
                continue;
            }
            let pid = profile_id_of(peer_id);
            if member_pids.iter().any(|p| p == &pid) {
                let _ = lan.send(
                    peer_id,
                    SIGNAL_SOCK,
                    0,
                    raw.as_bytes(),
                    peerparty_core::SendOpts::RELIABLE,
                );
            }
        }
    }
    ok_response(Json::obj(vec![]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lobby_create_ready_settings_and_leave_lifecycle() {
        let created = handle_message(
            "CREATE_LOBBY",
            &Json::obj(vec![
                ("lobbyType", Json::str("coop4")),
                ("maxMembers", Json::int(4)),
            ]),
            "12345",
            "api.braincloudservers.com",
        );
        assert_eq!(created.get("status").as_i64(), Some(200));
        let lid = created
            .get("data")
            .get_str("lobbyId")
            .expect("lobbyId")
            .to_string();

        let ready = handle_message(
            "UPDATE_READY",
            &Json::obj(vec![
                ("lobbyId", Json::str(&lid)),
                ("isReady", Json::Bool(true)),
            ]),
            "12345",
            "api.braincloudservers.com",
        );
        assert_eq!(ready.get("status").as_i64(), Some(200));

        let data = handle_message(
            "GET_LOBBY_DATA",
            &Json::obj(vec![("lobbyId", Json::str(&lid))]),
            "12345",
            "api.braincloudservers.com",
        );
        assert_eq!(data.get("status").as_i64(), Some(200));
        assert_eq!(data.get("data").get_str("lobbyType"), Some("coop4"));

        let left = handle_message(
            "LEAVE_LOBBY",
            &Json::obj(vec![("lobbyId", Json::str(&lid))]),
            "12345",
            "api.braincloudservers.com",
        );
        assert_eq!(left.get("status").as_i64(), Some(200));
    }

    #[test]
    fn create_honors_is_open_and_leave_reassigns_owner() {
        let created = handle_message(
            "CREATE_LOBBY",
            &Json::obj(vec![
                ("lobbyType", Json::str("private_room")),
                ("isOpen", Json::Bool(false)),
            ]),
            "12345",
            "api.braincloudservers.com",
        );
        assert_eq!(created.get("status").as_i64(), Some(200));
        assert_eq!(
            created.get("data").get("lobby").get("isOpen").as_bool(),
            Some(false)
        );
        let lid = created
            .get("data")
            .get_str("lobbyId")
            .expect("lobbyId")
            .to_string();
        {
            let mut st = lock_ordered(state(), LockLevel::SdkState, "braincloud.lobbies");
            if let Some(rec) = st.lobbies.get_mut(&lid) {
                rec.members.push(LobbyMember {
                    profile_id: "bc-profile-peer2".to_string(),
                    cx_id: "bc-cx-peer2".to_string(),
                    name: "Peer2".to_string(),
                    team: "all".to_string(),
                    is_ready: false,
                    extra: Json::obj(vec![]),
                });
            }
        }
        let left = handle_message(
            "LEAVE_LOBBY",
            &Json::obj(vec![("lobbyId", Json::str(&lid))]),
            "12345",
            "api.braincloudservers.com",
        );
        assert_eq!(left.get("status").as_i64(), Some(200));
        let data = handle_message(
            "GET_LOBBY_DATA",
            &Json::obj(vec![("lobbyId", Json::str(&lid))]),
            "12345",
            "api.braincloudservers.com",
        );
        assert_eq!(
            data.get("data").get_str("ownerProfileId"),
            Some("bc-profile-peer2")
        );
    }

    #[test]
    fn missing_lobby_and_invalid_lan_signal_do_not_panic() {
        let missing = handle_message(
            "GET_LOBBY_DATA",
            &Json::obj(vec![("lobbyId", Json::str("does-not-exist"))]),
            "12345",
            "api.braincloudservers.com",
        );
        assert_eq!(missing.get("status").as_i64(), Some(404));

        let join_missing = handle_message(
            "JOIN_LOBBY",
            &Json::obj(vec![("lobbyId", Json::str("does-not-exist"))]),
            "12345",
            "api.braincloudservers.com",
        );
        assert_eq!(join_missing.get("status").as_i64(), Some(404));

        let unknown_op = handle_message(
            "NO_SUCH_LOBBY_OP",
            &Json::obj(vec![]),
            "12345",
            "api.braincloudservers.com",
        );
        assert_eq!(unknown_op.get("status").as_i64(), Some(404));

        // Malformed LAN signal payloads must be ignored safely.
        on_lan_signal(PeerId([1; 16]), &[]);
        on_lan_signal(PeerId([1; 16]), &[0xFF, 0xFE, 0x80]);
        on_lan_signal(PeerId([1; 16]), b"{truncated");
        on_lan_signal(PeerId([1; 16]), br#"{"lobbyId":"x","signalData":{}}"#);
    }
}
