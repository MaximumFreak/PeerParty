//! TDF struct and asynchronous notification builders for Blaze sessions.

use std::collections::BTreeMap;

use peerparty_core::PeerId;

use super::super::tdf::{TdfObjectId, TdfObjectType, TdfTag, TdfType, TdfValue, TdfWriter};
use super::state::{
    COMP_MESSAGING, COMP_USERSESSIONS, LocalGame, NetInfo, PLAYER_STATE_ACTIVE_CONNECTED, blaze_id,
    hub, now_unix_secs, peer_net_info,
};

// ---- TDF Notification & Struct Builders ----

fn build_network_address(net: &NetInfo) -> TdfValue {
    let pair = TdfValue::Group(vec![
        (
            TdfTag::from_str_lossy("EXIP"),
            TdfValue::Group(vec![
                (
                    TdfTag::from_str_lossy("IP"),
                    TdfValue::VarInt(i64::from(net.ext_ip)),
                ),
                (
                    TdfTag::from_str_lossy("PORT"),
                    TdfValue::VarInt(i64::from(net.ext_port)),
                ),
            ]),
        ),
        (
            TdfTag::from_str_lossy("INIP"),
            TdfValue::Group(vec![
                (
                    TdfTag::from_str_lossy("IP"),
                    TdfValue::VarInt(i64::from(net.int_ip)),
                ),
                (
                    TdfTag::from_str_lossy("PORT"),
                    TdfValue::VarInt(i64::from(net.int_port)),
                ),
            ]),
        ),
    ]);
    TdfValue::union_valu(2, pair)
}

pub(super) fn build_extended_data_group(net: &NetInfo) -> TdfValue {
    TdfValue::Group(vec![
        (TdfTag::from_str_lossy("ADDR"), build_network_address(net)),
        (
            TdfTag::from_str_lossy("BPS"),
            TdfValue::String("lan".into()),
        ),
        (TdfTag::from_str_lossy("CTY"), TdfValue::String("US".into())),
        (TdfTag::from_str_lossy("HWFG"), TdfValue::VarInt(0)),
        (
            TdfTag::from_str_lossy("QDAT"),
            TdfValue::Group(vec![
                (TdfTag::from_str_lossy("DBPS"), TdfValue::VarInt(1_000_000)),
                (TdfTag::from_str_lossy("NATT"), TdfValue::VarInt(1)), // Open NAT
                (TdfTag::from_str_lossy("UBPS"), TdfValue::VarInt(1_000_000)),
            ]),
        ),
        (TdfTag::from_str_lossy("UATT"), TdfValue::VarInt(0)),
    ])
}

pub(super) fn build_user_identification(uid: i64, name: &str) -> TdfValue {
    TdfValue::Group(vec![
        (TdfTag::from_str_lossy("AID"), TdfValue::VarInt(uid)),
        (TdfTag::from_str_lossy("ALOC"), TdfValue::VarInt(1701729619)), // enUS
        (TdfTag::from_str_lossy("EXBB"), TdfValue::Blob(Vec::new())),
        (TdfTag::from_str_lossy("EXID"), TdfValue::VarInt(uid)),
        (TdfTag::from_str_lossy("ID"), TdfValue::VarInt(uid)),
        (
            TdfTag::from_str_lossy("NAME"),
            TdfValue::String(name.to_string()),
        ),
    ])
}

pub(super) fn build_user_added(peer: PeerId, name: &str, net: NetInfo) -> Vec<u8> {
    let mut w = TdfWriter::new();
    w.field("DATA", &build_extended_data_group(&net));
    w.field("USER", &build_user_identification(blaze_id(peer), name));
    w.into_bytes()
}

pub(super) fn build_extended_data_update(uid: i64, net: &NetInfo) -> Vec<u8> {
    let mut w = TdfWriter::new();
    w.field("DATA", &build_extended_data_group(net));
    w.int("USID", uid);
    w.into_bytes()
}

pub(super) fn build_game_data_group(game: &LocalGame) -> TdfValue {
    TdfValue::Group(vec![
        (
            TdfTag::from_str_lossy("ADMN"),
            TdfValue::VarIntList(vec![game.host_uid]),
        ),
        (
            TdfTag::from_str_lossy("ATTR"),
            TdfValue::string_map(&game.attrs),
        ),
        (
            TdfTag::from_str_lossy("CAP"),
            TdfValue::VarIntList(vec![i64::from(game.max_players), 0]),
        ),
        (TdfTag::from_str_lossy("GID"), TdfValue::VarInt(game.gid)),
        (
            TdfTag::from_str_lossy("GNAM"),
            TdfValue::String(game.name.clone()),
        ),
        (
            TdfTag::from_str_lossy("GSET"),
            TdfValue::VarInt(game.settings),
        ),
        (TdfTag::from_str_lossy("GSTA"), TdfValue::VarInt(game.state)),
        (
            TdfTag::from_str_lossy("HNET"),
            TdfValue::List {
                elem_type: TdfType::Union,
                items: vec![build_network_address(&game.host_net)],
            },
        ),
        (
            TdfTag::from_str_lossy("HSES"),
            TdfValue::VarInt(game.host_uid),
        ),
        (
            TdfTag::from_str_lossy("MCAP"),
            TdfValue::VarInt(i64::from(game.max_players)),
        ),
        (TdfTag::from_str_lossy("NTOP"), TdfValue::VarInt(1)), // Peer-to-peer full mesh
        (
            TdfTag::from_str_lossy("PHST"),
            TdfValue::Group(vec![
                (
                    TdfTag::from_str_lossy("HPID"),
                    TdfValue::VarInt(game.host_uid),
                ),
                (TdfTag::from_str_lossy("HSLT"), TdfValue::VarInt(0)),
            ]),
        ),
        (
            TdfTag::from_str_lossy("THST"),
            TdfValue::Group(vec![
                (
                    TdfTag::from_str_lossy("HPID"),
                    TdfValue::VarInt(game.host_uid),
                ),
                (TdfTag::from_str_lossy("HSLT"), TdfValue::VarInt(0)),
            ]),
        ),
    ])
}

fn build_player_data_group(gid: i64, uid: i64, name: &str, slot: i64, net: &NetInfo) -> TdfValue {
    TdfValue::Group(vec![
        (TdfTag::from_str_lossy("EXID"), TdfValue::VarInt(uid)),
        (TdfTag::from_str_lossy("GID"), TdfValue::VarInt(gid)),
        (TdfTag::from_str_lossy("LOC"), TdfValue::VarInt(1701729619)),
        (
            TdfTag::from_str_lossy("NAME"),
            TdfValue::String(name.to_string()),
        ),
        (TdfTag::from_str_lossy("PID"), TdfValue::VarInt(uid)),
        (TdfTag::from_str_lossy("PNET"), build_network_address(net)),
        (TdfTag::from_str_lossy("SID"), TdfValue::VarInt(slot)),
        (
            TdfTag::from_str_lossy("STAT"),
            TdfValue::VarInt(PLAYER_STATE_ACTIVE_CONNECTED),
        ),
        (TdfTag::from_str_lossy("UID"), TdfValue::VarInt(uid)),
    ])
}

pub(super) fn build_notify_game_setup(
    game: &LocalGame,
    local_uid: i64,
    local_name: &str,
) -> Vec<u8> {
    let mut roster: Vec<(i64, String, NetInfo)> = Vec::new();
    let local_net = hub().net_info.lock().clone();
    if let Some(lan) = crate::net::lan_if_started()
        && let Some(lobby) = lan.lobby(&game.lobby_id)
    {
        for m in &lobby.members {
            let uid = blaze_id(m.id);
            let pname = if uid == local_uid {
                local_name.to_string()
            } else {
                lan.peer_name(m.id).unwrap_or_else(|| "Player".into())
            };
            let pnet = if uid == local_uid {
                local_net.clone()
            } else {
                peer_net_info(lan, m.id)
            };
            roster.push((uid, pname, pnet));
        }
    }
    if !roster.iter().any(|(uid, _, _)| *uid == local_uid) {
        roster.push((local_uid, local_name.to_string(), local_net));
    }
    // Keep the host in slot 0 so PHST/THST HSLT=0 matches PROS.
    if let Some(pos) = roster.iter().position(|(uid, _, _)| *uid == game.host_uid)
        && pos != 0
    {
        roster.swap(0, pos);
    }
    let players: Vec<TdfValue> = roster
        .iter()
        .enumerate()
        .map(|(slot, (uid, pname, pnet))| {
            build_player_data_group(game.gid, *uid, pname, slot as i64, pnet)
        })
        .collect();
    let mut w = TdfWriter::new();
    w.field("GAME", &build_game_data_group(game));
    w.field(
        "PROS",
        &TdfValue::List {
            elem_type: TdfType::Group,
            items: players,
        },
    );
    w.field("REAS", &TdfValue::unset_union());
    w.into_bytes()
}

pub(super) fn build_notify_player_joining(
    gid: i64,
    uid: i64,
    name: &str,
    slot: i64,
    net: &NetInfo,
) -> Vec<u8> {
    let mut w = TdfWriter::new();
    w.int("GID", gid);
    w.field("PDAT", &build_player_data_group(gid, uid, name, slot, net));
    w.into_bytes()
}

pub(super) fn build_notify_player_state_change(gid: i64, uid: i64, state: i64) -> Vec<u8> {
    let mut w = TdfWriter::new();
    w.int("GID", gid);
    w.int("PID", uid);
    w.int("STAT", state);
    w.into_bytes()
}

pub(super) fn build_notify_player_join_completed(gid: i64, uid: i64) -> Vec<u8> {
    let mut w = TdfWriter::new();
    w.int("GID", gid);
    w.int("PID", uid);
    w.into_bytes()
}

pub(super) fn build_gid_payload(gid: i64) -> Vec<u8> {
    let mut w = TdfWriter::new();
    w.int("GID", gid);
    w.into_bytes()
}

pub(super) fn build_notify_message(msg_id: i64, from_uid: i64, to_uid: i64, text: &str) -> Vec<u8> {
    let mut attrs = BTreeMap::new();
    attrs.insert("body".into(), text.to_string());
    let mut w = TdfWriter::new();
    w.int("FLAG", 0);
    w.int("MGID", msg_id);
    w.field(
        "PYLD",
        &TdfValue::Group(vec![
            (TdfTag::from_str_lossy("ATTR"), TdfValue::string_map(&attrs)),
            (TdfTag::from_str_lossy("FLAG"), TdfValue::VarInt(0)),
            (TdfTag::from_str_lossy("STAT"), TdfValue::VarInt(0)),
            (TdfTag::from_str_lossy("TAG"), TdfValue::VarInt(0)),
            (
                TdfTag::from_str_lossy("TARG"),
                TdfValue::ObjectId(TdfObjectId {
                    component: COMP_USERSESSIONS,
                    entity_type: 1,
                    entity_id: to_uid,
                }),
            ),
            (
                TdfTag::from_str_lossy("TYPE"),
                TdfValue::ObjectType(TdfObjectType {
                    component: COMP_MESSAGING,
                    entity_type: 1,
                }),
            ),
        ]),
    );
    w.field(
        "SRCE",
        &TdfValue::ObjectId(TdfObjectId {
            component: COMP_USERSESSIONS,
            entity_type: 1,
            entity_id: from_uid,
        }),
    );
    w.int("TIME", now_unix_secs());
    w.into_bytes()
}
