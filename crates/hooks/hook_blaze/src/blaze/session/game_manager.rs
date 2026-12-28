//! Blaze GameManager (`0x0004`) RPC handlers.

use std::collections::BTreeMap;
use std::sync::atomic::Ordering;

use peerparty_core::{Attr, JoinResult, Lan, Lobby, Member, PeerId, Permission, Query, Value};

use super::super::NS;
use super::super::frame::FireFrame;
use super::super::tdf::{TdfTag, TdfType, TdfValue, TdfWriter, find_field};
use super::builders::{
    build_game_data_group, build_gid_payload, build_notify_game_setup,
    build_notify_player_join_completed, build_notify_player_state_change,
};
use super::state::{
    CMD_GM_ADVANCE_GAME_STATE, CMD_GM_CANCEL_MATCHMAKING, CMD_GM_CREATE_GAME,
    CMD_GM_CREATE_OR_JOIN_GAME, CMD_GM_DESTROY_GAME, CMD_GM_FINALIZE_GAME_CREATION,
    CMD_GM_GET_GAME_DATA_FROM_ID, CMD_GM_GET_GAME_LIST_SNAPSHOT, CMD_GM_JOIN_GAME,
    CMD_GM_LEAVE_GAME_BY_GROUP, CMD_GM_REMOVE_PLAYER, CMD_GM_RESET_DEDICATED_SERVER,
    CMD_GM_SET_GAME_ATTRIBUTES, CMD_GM_SET_GAME_SETTINGS, CMD_GM_SET_PLAYER_ATTRIBUTES,
    CMD_GM_SET_PLAYER_CAPACITY, CMD_GM_START_MATCHMAKING, CMD_GM_UPDATE_HOST_MIGRATION,
    CMD_GM_UPDATE_MESH_CONNECTION, COMP_GAMEMANAGER, GAME_STATE_PRE_GAME, JOIN_WAIT, LocalGame,
    MM_SUCCESS_CREATED, MM_SUCCESS_JOINED, NEXT_GAME_ID, NEXT_MM_ID, NOTIFY_GM_GAME_REMOVED,
    NOTIFY_GM_GAME_SETTINGS_CHANGE, NOTIFY_GM_GAME_SETUP, NOTIFY_GM_GAME_STATE_CHANGE,
    NOTIFY_GM_MATCHMAKING_FINISHED, NOTIFY_GM_PLATFORM_HOST_INITIALIZED,
    NOTIFY_GM_PLAYER_JOIN_COMPLETED, NOTIFY_GM_PLAYER_REMOVED, NOTIFY_GM_PLAYER_STATE_CHANGE,
    PLAYER_STATE_ACTIVE_CONNECTED, SEARCH_WAIT, blaze_id, game_id_from_lobby, hub,
    lobby_id_from_game_id, local_identity, now_unix_secs, peer_net_info,
};

// ---- Component 0x0004: GameManager ----

pub(super) fn handle_game_manager(
    req: &FireFrame,
    fields: &[(TdfTag, TdfValue)],
) -> (FireFrame, Vec<FireFrame>) {
    let (me, local_uid, local_name) = local_identity();
    let mut w = TdfWriter::new();
    let mut notifs = Vec::new();

    match req.command {
        CMD_GM_CREATE_GAME => {
            if let Some(err) =
                handle_gm_create_game(req, me, local_uid, &local_name, fields, &mut w, &mut notifs)
            {
                return (err, Vec::new());
            }
        }
        CMD_GM_DESTROY_GAME => {
            if let Some(err) = handle_gm_destroy_game(req, local_uid, fields, &mut w, &mut notifs) {
                return (err, Vec::new());
            }
        }
        CMD_GM_ADVANCE_GAME_STATE => {
            if let Some(err) = handle_gm_advance_state(req, local_uid, fields, &mut notifs) {
                return (err, Vec::new());
            }
        }
        CMD_GM_SET_GAME_SETTINGS => {
            if let Some(err) = handle_gm_set_settings(req, local_uid, fields, &mut notifs) {
                return (err, Vec::new());
            }
        }
        CMD_GM_SET_PLAYER_CAPACITY => {
            if let Some(err) = handle_gm_set_capacity(req, local_uid, fields) {
                return (err, Vec::new());
            }
        }
        CMD_GM_SET_GAME_ATTRIBUTES => {
            if let Some(err) = handle_gm_set_game_attrs(req, local_uid, fields) {
                return (err, Vec::new());
            }
        }
        CMD_GM_SET_PLAYER_ATTRIBUTES => {
            if let Some(err) = handle_gm_set_player_attrs(req, fields) {
                return (err, Vec::new());
            }
        }
        CMD_GM_JOIN_GAME | CMD_GM_CREATE_OR_JOIN_GAME => {
            if let Some(err) = handle_gm_join_or_create(
                req,
                me,
                local_uid,
                &local_name,
                fields,
                &mut w,
                &mut notifs,
            ) {
                return (err, Vec::new());
            }
        }
        CMD_GM_REMOVE_PLAYER | CMD_GM_LEAVE_GAME_BY_GROUP => {
            handle_gm_remove_player(req.command, local_uid, fields, &mut notifs);
        }
        CMD_GM_START_MATCHMAKING => {
            if let Some(err) = handle_gm_start_matchmaking(
                req,
                me,
                local_uid,
                &local_name,
                fields,
                &mut w,
                &mut notifs,
            ) {
                return (err, Vec::new());
            }
        }
        CMD_GM_UPDATE_MESH_CONNECTION => {
            let gid = find_field(fields, "GID")
                .and_then(TdfValue::as_i64)
                .unwrap_or(0);
            notifs.push(FireFrame::notify(
                COMP_GAMEMANAGER,
                NOTIFY_GM_PLAYER_STATE_CHANGE,
                build_notify_player_state_change(gid, local_uid, PLAYER_STATE_ACTIVE_CONNECTED),
            ));
            notifs.push(FireFrame::notify(
                COMP_GAMEMANAGER,
                NOTIFY_GM_PLAYER_JOIN_COMPLETED,
                build_notify_player_join_completed(gid, local_uid),
            ));
        }
        CMD_GM_GET_GAME_LIST_SNAPSHOT | CMD_GM_GET_GAME_DATA_FROM_ID => {
            let games = collect_visible_games();
            let items: Vec<TdfValue> = games.iter().map(build_game_data_group).collect();
            w.field(
                "GDAT",
                &TdfValue::List {
                    elem_type: TdfType::Group,
                    items,
                },
            );
        }
        CMD_GM_CANCEL_MATCHMAKING
        | CMD_GM_FINALIZE_GAME_CREATION
        | CMD_GM_UPDATE_HOST_MIGRATION
        | CMD_GM_RESET_DEDICATED_SERVER => {}
        _ => {}
    }

    (FireFrame::response(req, w.into_bytes()), notifs)
}

fn handle_gm_create_game(
    req: &FireFrame,
    me: PeerId,
    local_uid: i64,
    local_name: &str,
    fields: &[(TdfTag, TdfValue)],
    w: &mut TdfWriter,
    notifs: &mut Vec<FireFrame>,
) -> Option<FireFrame> {
    let Ok(game) = create_local_game(me, local_uid, fields) else {
        return Some(FireFrame::error_reply(req, 0x0002, Vec::new()));
    };
    let gid = game.gid;
    w.int("GID", gid);
    notifs.push(FireFrame::notify(
        COMP_GAMEMANAGER,
        NOTIFY_GM_GAME_SETUP,
        build_notify_game_setup(&game, local_uid, local_name),
    ));
    notifs.push(FireFrame::notify(
        COMP_GAMEMANAGER,
        NOTIFY_GM_PLATFORM_HOST_INITIALIZED,
        build_gid_payload(gid),
    ));
    None
}

fn handle_gm_destroy_game(
    req: &FireFrame,
    local_uid: i64,
    fields: &[(TdfTag, TdfValue)],
    w: &mut TdfWriter,
    notifs: &mut Vec<FireFrame>,
) -> Option<FireFrame> {
    let gid = find_field(fields, "GID")
        .and_then(TdfValue::as_i64)
        .unwrap_or(0);
    let game = {
        let mut games = hub().games.lock();
        match games.get(&gid) {
            Some(g) if g.host_uid == local_uid => games.remove(&gid),
            _ => return Some(FireFrame::error_reply(req, 0x0002, Vec::new())),
        }
    };
    if let Some(game) = game
        && let Some(lan) = crate::net::lan_if_started()
    {
        let _ = lan.destroy(&game.lobby_id);
    }
    w.int("GID", gid);
    let mut nw = TdfWriter::new();
    nw.int("GID", gid);
    nw.int("REAS", 0);
    notifs.push(FireFrame::notify(
        COMP_GAMEMANAGER,
        NOTIFY_GM_GAME_REMOVED,
        nw.into_bytes(),
    ));
    None
}

fn update_game(
    req: &FireFrame,
    gid: i64,
    local_uid: i64,
    f: impl FnOnce(&mut LocalGame),
) -> Option<FireFrame> {
    let updated = {
        let mut games = hub().games.lock();
        let Some(game) = games.get_mut(&gid) else {
            return Some(FireFrame::error_reply(req, 0x0002, Vec::new()));
        };
        if game.host_uid != local_uid {
            return Some(FireFrame::error_reply(req, 0x0002, Vec::new()));
        }
        f(game);
        game.clone()
    };
    sync_game_to_lan(&updated);
    None
}

fn handle_gm_advance_state(
    req: &FireFrame,
    local_uid: i64,
    fields: &[(TdfTag, TdfValue)],
    notifs: &mut Vec<FireFrame>,
) -> Option<FireFrame> {
    let gid = find_field(fields, "GID")
        .and_then(TdfValue::as_i64)
        .unwrap_or(0);
    let state = find_field(fields, "GSTA")
        .and_then(TdfValue::as_i64)
        .unwrap_or(GAME_STATE_PRE_GAME);
    if let Some(err) = update_game(req, gid, local_uid, |game| {
        game.state = state;
    }) {
        return Some(err);
    }
    let mut nw = TdfWriter::new();
    nw.int("GID", gid);
    nw.int("GSTA", state);
    notifs.push(FireFrame::notify(
        COMP_GAMEMANAGER,
        NOTIFY_GM_GAME_STATE_CHANGE,
        nw.into_bytes(),
    ));
    None
}

fn handle_gm_set_settings(
    req: &FireFrame,
    local_uid: i64,
    fields: &[(TdfTag, TdfValue)],
    notifs: &mut Vec<FireFrame>,
) -> Option<FireFrame> {
    let gid = find_field(fields, "GID")
        .and_then(TdfValue::as_i64)
        .unwrap_or(0);
    let settings = find_field(fields, "GSET")
        .and_then(TdfValue::as_i64)
        .unwrap_or(0);
    if let Some(err) = update_game(req, gid, local_uid, |game| {
        game.settings = settings;
    }) {
        return Some(err);
    }
    let mut nw = TdfWriter::new();
    nw.int("ATTR", settings);
    nw.int("GID", gid);
    notifs.push(FireFrame::notify(
        COMP_GAMEMANAGER,
        NOTIFY_GM_GAME_SETTINGS_CHANGE,
        nw.into_bytes(),
    ));
    None
}

fn parse_max_players(fields: &[(TdfTag, TdfValue)]) -> u32 {
    find_field(fields, "PCAP")
        .and_then(|v| match v {
            TdfValue::List { items, .. } => items
                .first()
                .and_then(TdfValue::as_u64)
                .map(|n| u32::try_from(n).unwrap_or(u32::MAX).clamp(1, 64)),
            TdfValue::VarIntList(items) => items.first().map(|&n| n.clamp(1, 64) as u32),
            _ => None,
        })
        .unwrap_or(8)
}

fn handle_gm_set_capacity(
    req: &FireFrame,
    local_uid: i64,
    fields: &[(TdfTag, TdfValue)],
) -> Option<FireFrame> {
    let gid = find_field(fields, "GID")
        .and_then(TdfValue::as_i64)
        .unwrap_or(0);
    let cap = parse_max_players(fields);
    update_game(req, gid, local_uid, |game| {
        game.max_players = cap;
    })
}

fn handle_gm_set_game_attrs(
    req: &FireFrame,
    local_uid: i64,
    fields: &[(TdfTag, TdfValue)],
) -> Option<FireFrame> {
    const MAX_GAME_ATTRS: usize = 64;
    let gid = find_field(fields, "GID")
        .and_then(TdfValue::as_i64)
        .unwrap_or(0);
    let attrs = find_field(fields, "ATTR")
        .map(TdfValue::as_string_map)
        .unwrap_or_default();
    update_game(req, gid, local_uid, |game| {
        for (k, v) in attrs {
            if game.attrs.contains_key(&k) || game.attrs.len() < MAX_GAME_ATTRS {
                game.attrs.insert(k, v);
            }
        }
    })
}

fn handle_gm_set_player_attrs(req: &FireFrame, fields: &[(TdfTag, TdfValue)]) -> Option<FireFrame> {
    const MAX_GAME_ATTRS: usize = 64;
    let gid = find_field(fields, "GID")
        .and_then(TdfValue::as_i64)
        .unwrap_or(0);
    if let Some(attrs) = find_field(fields, "ATTR").map(TdfValue::as_string_map)
        && let Some(lan) = crate::net::lan_if_started()
    {
        let lobby_id = lobby_id_from_game_id(gid);
        let member_attrs: Vec<Attr> = attrs
            .into_iter()
            .take(MAX_GAME_ATTRS)
            .map(|(k, v)| Attr {
                key: k,
                value: Value::Str(v),
                public: true,
            })
            .collect();
        if let Err(err) = lan.update(&lobby_id, None, &member_attrs, &[]) {
            crate::log!("blaze: lan.update player attrs failed for game {gid}: {err:?}");
            return Some(FireFrame::error_reply(req, 0x0002, Vec::new()));
        }
    }
    None
}

fn handle_gm_join_or_create(
    req: &FireFrame,
    me: PeerId,
    local_uid: i64,
    local_name: &str,
    fields: &[(TdfTag, TdfValue)],
    w: &mut TdfWriter,
    notifs: &mut Vec<FireFrame>,
) -> Option<FireFrame> {
    let req_gid = find_field(fields, "GID").and_then(TdfValue::as_i64);
    let joined = join_existing_lan_game(req_gid);
    let game = match joined {
        Some(g) => g,
        None if req.command == CMD_GM_CREATE_OR_JOIN_GAME => {
            let Ok(g) = create_local_game(me, local_uid, fields) else {
                return Some(FireFrame::error_reply(req, 0x0002, Vec::new()));
            };
            g
        }
        None => {
            return Some(FireFrame::error_reply(req, 0x0002, Vec::new()));
        }
    };
    let gid = game.gid;
    w.int("GID", gid);
    w.int("JGS", 0);
    notifs.push(FireFrame::notify(
        COMP_GAMEMANAGER,
        NOTIFY_GM_GAME_SETUP,
        build_notify_game_setup(&game, local_uid, local_name),
    ));
    notifs.push(FireFrame::notify(
        COMP_GAMEMANAGER,
        NOTIFY_GM_PLAYER_STATE_CHANGE,
        build_notify_player_state_change(gid, local_uid, PLAYER_STATE_ACTIVE_CONNECTED),
    ));
    notifs.push(FireFrame::notify(
        COMP_GAMEMANAGER,
        NOTIFY_GM_PLAYER_JOIN_COMPLETED,
        build_notify_player_join_completed(gid, local_uid),
    ));
    None
}

fn handle_gm_remove_player(
    command: u16,
    local_uid: i64,
    fields: &[(TdfTag, TdfValue)],
    notifs: &mut Vec<FireFrame>,
) {
    let gid = find_field(fields, "GID")
        .and_then(TdfValue::as_i64)
        .unwrap_or(0);
    let pid = find_field(fields, "PID")
        .and_then(TdfValue::as_i64)
        .unwrap_or(local_uid);
    let removing_self = command == CMD_GM_LEAVE_GAME_BY_GROUP || pid == local_uid;
    if removing_self {
        if let Some(lan) = crate::net::lan_if_started() {
            let _ = lan.leave(&lobby_id_from_game_id(gid));
        }
        hub().games.lock().remove(&gid);
    }
    let mut nw = TdfWriter::new();
    nw.int("GID", gid);
    nw.int("PID", pid);
    nw.int("REAS", 6);
    notifs.push(FireFrame::notify(
        COMP_GAMEMANAGER,
        NOTIFY_GM_PLAYER_REMOVED,
        nw.into_bytes(),
    ));
}

fn handle_gm_start_matchmaking(
    req: &FireFrame,
    me: PeerId,
    local_uid: i64,
    local_name: &str,
    fields: &[(TdfTag, TdfValue)],
    w: &mut TdfWriter,
    notifs: &mut Vec<FireFrame>,
) -> Option<FireFrame> {
    let msid = NEXT_MM_ID.fetch_add(1, Ordering::Relaxed) as i64;
    let (game, mm_result) = match join_existing_lan_game(None) {
        Some(g) => (g, MM_SUCCESS_JOINED),
        None => {
            let Ok(g) = create_local_game(me, local_uid, fields) else {
                return Some(FireFrame::error_reply(req, 0x0002, Vec::new()));
            };
            (g, MM_SUCCESS_CREATED)
        }
    };
    w.int("MSID", msid);
    let gid = game.gid;
    let mut mm = TdfWriter::new();
    mm.int("FIT", 100);
    mm.int("GID", gid);
    mm.int("MAXF", 100);
    mm.int("MSID", msid);
    mm.int("RSLT", mm_result);
    mm.int("USID", local_uid);
    notifs.push(FireFrame::notify(
        COMP_GAMEMANAGER,
        NOTIFY_GM_MATCHMAKING_FINISHED,
        mm.into_bytes(),
    ));
    notifs.push(FireFrame::notify(
        COMP_GAMEMANAGER,
        NOTIFY_GM_GAME_SETUP,
        build_notify_game_setup(&game, local_uid, local_name),
    ));
    notifs.push(FireFrame::notify(
        COMP_GAMEMANAGER,
        NOTIFY_GM_PLAYER_STATE_CHANGE,
        build_notify_player_state_change(gid, local_uid, PLAYER_STATE_ACTIVE_CONNECTED),
    ));
    notifs.push(FireFrame::notify(
        COMP_GAMEMANAGER,
        NOTIFY_GM_PLAYER_JOIN_COMPLETED,
        build_notify_player_join_completed(gid, local_uid),
    ));
    None
}

fn create_local_game(
    me: PeerId,
    local_uid: i64,
    fields: &[(TdfTag, TdfValue)],
) -> Result<LocalGame, ()> {
    let name = find_field(fields, "GNAM")
        .and_then(TdfValue::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("PeerParty LAN")
        .to_string();
    let settings = find_field(fields, "GSET")
        .and_then(TdfValue::as_i64)
        .unwrap_or(0x0107);
    let max_players = parse_max_players(fields);
    const MAX_GAME_ATTRS: usize = 64;
    let mut attrs = find_field(fields, "ATTR")
        .map(TdfValue::as_string_map)
        .unwrap_or_default();
    if attrs.len() > MAX_GAME_ATTRS {
        attrs = attrs.into_iter().take(MAX_GAME_ATTRS).collect();
    }
    let host_net = hub().net_info.lock().clone();

    let seq = NEXT_GAME_ID.fetch_add(1, Ordering::Relaxed);
    let peer_mix = ((local_uid as u64).wrapping_mul(0x9E37_79B9) & 0xFF) << 23;
    let ts_bits = (now_unix_secs() as u64 & 0x1FFF) << 10;
    let seq_bits = seq & 0x03FF;
    let raw_gid = (peer_mix | ts_bits | seq_bits) & 0x7FFF_FFFF;
    let gid = if raw_gid == 0 { 1 } else { raw_gid as i64 };
    let lobby_id = lobby_id_from_game_id(gid);

    let game = LocalGame {
        gid,
        lobby_id: lobby_id.clone(),
        name,
        state: GAME_STATE_PRE_GAME,
        settings,
        max_players,
        attrs,
        host_uid: local_uid,
        host_net,
    };

    const MAX_GAMES: usize = 64;
    if hub().games.lock().len() >= MAX_GAMES {
        crate::log!("blaze: game limit reached ({MAX_GAMES}); rejecting create_local_game");
        return Err(());
    }

    if let Some(lan) = crate::net::lan() {
        let lobby = lobby_from_game(&game, me);
        if let Err(err) = lan.create_lobby(lobby) {
            crate::log!("blaze: create_lobby failed for game {gid}: {err:?}");
            return Err(());
        }
    }

    let mut games = hub().games.lock();
    if !games.contains_key(&gid) && games.len() >= MAX_GAMES {
        drop(games);
        if let Some(lan) = crate::net::lan() {
            let _ = lan.leave(&lobby_id);
        }
        crate::log!("blaze: game limit raced ({MAX_GAMES}); leaving lobby {lobby_id}");
        return Err(());
    }
    games.insert(gid, game.clone());
    Ok(game)
}

fn lobby_from_game(game: &LocalGame, owner: PeerId) -> Lobby {
    let mut attrs = vec![
        Attr {
            key: "_name".into(),
            value: Value::Str(game.name.clone()),
            public: true,
        },
        Attr {
            key: "_state".into(),
            value: Value::Int(game.state),
            public: true,
        },
        Attr {
            key: "_settings".into(),
            value: Value::Int(game.settings),
            public: true,
        },
        Attr {
            key: "_port".into(),
            value: Value::Int(i64::from(game.host_net.ext_port)),
            public: true,
        },
    ];
    for (k, v) in &game.attrs {
        attrs.push(Attr {
            key: format!("a:{k}"),
            value: Value::Str(v.clone()),
            public: true,
        });
    }
    Lobby {
        id: game.lobby_id.clone(),
        namespace: NS.into(),
        owner,
        bucket: String::new(),
        max_members: game.max_players,
        permission: Permission::Public,
        allow_invites: true,
        host_migration: true,
        join_by_id: true,
        attrs,
        members: vec![Member {
            id: owner,
            attrs: Vec::new(),
        }],
        claim: Default::default(),
    }
}

fn game_from_lobby(lan: &Lan, lobby: &Lobby) -> LocalGame {
    let gid = game_id_from_lobby(&lobby.id);
    let mut name = "PeerParty LAN".to_string();
    let mut state = GAME_STATE_PRE_GAME;
    let mut settings = 0x0107i64;
    let mut attr_port: Option<u16> = None;
    let mut attrs = BTreeMap::new();
    for attr in &lobby.attrs {
        match (attr.key.as_str(), &attr.value) {
            ("_name", Value::Str(s)) => name = s.clone(),
            ("_state", Value::Int(v)) => state = *v,
            ("_settings", Value::Int(v)) => settings = *v,
            ("_port", Value::Int(v)) => {
                if let Ok(p) = u16::try_from(*v)
                    && p > 0
                {
                    attr_port = Some(p);
                }
            }
            (k, Value::Str(v)) if k.starts_with("a:") => {
                attrs.insert(k[2..].to_string(), v.clone());
            }
            _ => {}
        }
    }
    let mut host_net = peer_net_info(lan, lobby.owner);
    if let Some(p) = attr_port
        && host_net.ext_port == 3659
    {
        host_net.ext_port = p;
        host_net.int_port = p;
    }
    LocalGame {
        gid,
        lobby_id: lobby.id.clone(),
        name,
        state,
        settings,
        max_players: lobby.max_members.max(1),
        attrs,
        host_uid: blaze_id(lobby.owner),
        host_net,
    }
}

fn sync_game_to_lan(game: &LocalGame) {
    if let Some(lan) = crate::net::lan_if_started() {
        let existing_owner = lan.lobby(&game.lobby_id).map(|l| l.owner);
        let owner = existing_owner.unwrap_or_else(|| lan.me());
        let edited = lobby_from_game(game, owner);
        if let Err(err) = lan.update(&game.lobby_id, Some(&edited), &[], &[]) {
            crate::log!("blaze gm: lan.update({}) failed: {err:?}", game.lobby_id);
        }
    }
}

fn search_lan_lobbies(lan: &Lan) -> Vec<Lobby> {
    let search_id = lan.search(Query::new(NS));
    hub()
        .wait_search_result(search_id, SEARCH_WAIT)
        .unwrap_or_else(|| lan.my_lobbies(NS))
}

fn join_existing_lan_game(want_gid: Option<i64>) -> Option<LocalGame> {
    if let Some(gid) = want_gid
        && let Some(local) = hub().games.lock().get(&gid).cloned()
    {
        return Some(local);
    }
    let lan = crate::net::lan()?;
    let lobbies = search_lan_lobbies(lan);
    let target = lobbies.into_iter().find(|l| {
        if let Some(gid) = want_gid {
            game_id_from_lobby(&l.id) == gid
        } else {
            l.owner != lan.me()
        }
    })?;

    if target.owner != lan.me() {
        hub().join_results.lock().remove(&target.id);
        let _ = lan.join(&target);
        let joined = match hub()
            .wait_join_result(&target.id, JOIN_WAIT, || lan.lobby(&target.id).is_some())
        {
            Some(res) => matches!(res, JoinResult::Ok),
            None => lan.lobby(&target.id).is_some(),
        };
        if !joined {
            return None;
        }
    }
    const MAX_GAMES: usize = 64;
    let game = game_from_lobby(lan, &target);
    let mut games = hub().games.lock();
    if games.contains_key(&game.gid) || games.len() < MAX_GAMES {
        games.insert(game.gid, game.clone());
    }
    Some(game)
}

fn collect_visible_games() -> Vec<LocalGame> {
    let mut by_id: BTreeMap<i64, LocalGame> = hub()
        .games
        .lock()
        .iter()
        .map(|(&gid, g)| (gid, g.clone()))
        .collect();
    if let Some(lan) = crate::net::lan_if_started() {
        for lobby in search_lan_lobbies(lan) {
            let g = game_from_lobby(lan, &lobby);
            by_id.entry(g.gid).or_insert(g);
        }
    }
    by_id.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blaze::session::state::NetInfo;

    #[test]
    fn parse_max_players_clamps_before_narrowing() {
        let pcap_list = [(
            TdfTag::from_str_lossy("PCAP"),
            TdfValue::List {
                elem_type: TdfType::VarInt,
                items: vec![TdfValue::VarInt(0x1_0000_0000)],
            },
        )];
        assert_eq!(parse_max_players(&pcap_list), 64);

        let pcap_varint_list = [(
            TdfTag::from_str_lossy("PCAP"),
            TdfValue::VarIntList(vec![0x1_0000_0000]),
        )];
        assert_eq!(parse_max_players(&pcap_varint_list), 64);

        let pcap_zero = [(
            TdfTag::from_str_lossy("PCAP"),
            TdfValue::VarIntList(vec![0]),
        )];
        assert_eq!(parse_max_players(&pcap_zero), 1);

        assert_eq!(parse_max_players(&[]), 8);
    }

    #[test]
    fn create_local_game_rejects_when_max_games_reached() {
        let mut inserted = Vec::new();
        {
            let mut games = hub().games.lock();
            for i in 0..64i64 {
                let gid = 900_000 + i;
                if games.len() >= 64 {
                    break;
                }
                if games.contains_key(&gid) {
                    continue;
                }
                games.insert(
                    gid,
                    LocalGame {
                        gid,
                        lobby_id: lobby_id_from_game_id(gid),
                        name: "cap-fill".to_string(),
                        state: GAME_STATE_PRE_GAME,
                        settings: 0,
                        max_players: 4,
                        attrs: BTreeMap::new(),
                        host_uid: 1,
                        host_net: NetInfo::default(),
                    },
                );
                inserted.push(gid);
            }
        }
        let res = create_local_game(PeerId([0x11; 16]), 42, &[]);
        {
            let mut games = hub().games.lock();
            for gid in inserted {
                games.remove(&gid);
            }
        }
        assert!(res.is_err());
    }
}
