//! brainCloud lobbies, matchmaking, and RTT lobby lifecycle notifications over PeerParty LAN.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use peerparty_core::sync::traced::Mutex;
use peerparty_core::{Lobby, PeerId, Permission, Query};

use crate::sys::lock_order::{LockLevel, lock_ordered};
use crate::util::baas::{attr_str, pub_attr};
use crate::util::json::Json;

use super::auth::{
    REASON_NOT_FOUND, cx_id_of, err_response, local_cx_id, local_player_name, local_profile_id,
    now_ms, ok_response, profile_id_of, truncate_utf8,
};
use super::errors::LobbySyncError;
use super::{LOBBY_NS, hub as ws};

mod ops;
#[cfg(test)]
mod tests;

use ops::{
    handle_create, handle_find_or_create, handle_get_instances, handle_get_lobby_data, handle_join,
    handle_leave, handle_send_signal, handle_switch_team, handle_update_ready,
    handle_update_settings,
};

const MAX_LOBBIES: usize = 64;
const MAX_MEMBERS_PER_LOBBY: usize = 64;
const MAX_SIGNAL_BYTES: usize = 64 * 1024;
const MAX_EXTRA_BYTES: usize = 16 * 1024;
const SEARCH_TIMEOUT: Duration = Duration::from_millis(250);

pub(super) fn bounded_json(v: &Json, max_bytes: usize) -> Json {
    if matches!(v, Json::Null) || v.to_string().len() > max_bytes {
        Json::obj(vec![])
    } else {
        v.clone()
    }
}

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
        .map(|j| bounded_json(&j, MAX_EXTRA_BYTES))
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
                    extra: bounded_json(m.get("extra"), MAX_EXTRA_BYTES),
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
    let extra = bounded_json(data.get("extraJson"), MAX_EXTRA_BYTES);
    LobbyMember {
        profile_id: local_profile_id(),
        cx_id: local_cx_id(),
        name: local_player_name(),
        team,
        is_ready,
        extra,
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
