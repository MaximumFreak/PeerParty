//! MPSD Contract 107 session and member JSON rendering helpers.

use peerparty_core::{Lobby, Member, PeerId};

use super::types::{CONTRACT_VERSION, jattr, merge_json, meta, peer_device_token, set_field, text};
use crate::util::json::Json;

pub(super) fn default_constants(max_members: u32, my_xuid: u64) -> Json {
    let initiators = if my_xuid != 0 {
        vec![Json::str(my_xuid.to_string())]
    } else {
        Vec::new()
    };
    Json::obj(vec![
        (
            "system",
            Json::obj(vec![
                ("version", Json::u64(1)),
                ("maxMembersCount", Json::u64(u64::from(max_members))),
                ("visibility", Json::str("open")),
                ("initiators", Json::Arr(initiators)),
                ("capabilities", Json::obj(vec![])),
            ]),
        ),
        ("custom", Json::obj(vec![])),
    ])
}

pub(super) fn default_properties(my_xuid: u64) -> Json {
    let owners = if my_xuid != 0 {
        vec![Json::str(my_xuid.to_string())]
    } else {
        Vec::new()
    };
    Json::obj(vec![
        (
            "system",
            Json::obj(vec![
                ("keywords", Json::Arr(Vec::new())),
                ("owners", Json::Arr(owners)),
                ("joinRestriction", Json::str("none")),
                ("readRestriction", Json::str("none")),
                ("closed", Json::Bool(false)),
                ("locked", Json::Bool(false)),
                ("turn", Json::Arr(Vec::new())),
            ]),
        ),
        ("custom", Json::obj(vec![])),
    ])
}

pub(super) fn default_member_json(
    peer: PeerId,
    xuid: u64,
    gamertag: &str,
    title_id: u32,
    now: &str,
) -> Json {
    Json::obj(vec![
        ("xuid", Json::str(xuid.to_string())),
        ("gamertag", Json::str(gamertag)),
        ("deviceToken", Json::str(peer_device_token(peer))),
        ("nat", Json::str("open")),
        ("activeTitleId", Json::str(title_id.to_string())),
        ("joinTime", Json::str(now)),
        ("reserved", Json::Bool(false)),
        (
            "constants",
            Json::obj(vec![
                (
                    "system",
                    Json::obj(vec![
                        ("xuid", Json::str(xuid.to_string())),
                        ("initialize", Json::Bool(false)),
                    ]),
                ),
                ("custom", Json::obj(vec![])),
            ]),
        ),
        (
            "properties",
            Json::obj(vec![
                (
                    "system",
                    Json::obj(vec![
                        ("active", Json::Bool(true)),
                        ("ready", Json::Bool(false)),
                    ]),
                ),
                ("custom", Json::obj(vec![])),
            ]),
        ),
    ])
}

pub(super) fn apply_member_patch(member_json: &mut Json, patch: &Json, peer: PeerId, xuid: u64) {
    if !patch.get("constants").is_null() {
        let mut cur = member_json.get("constants").clone();
        merge_json(&mut cur, patch.get("constants"));
        set_field(member_json, "constants", cur);
    }
    if !patch.get("properties").is_null() {
        let mut cur = member_json.get("properties").clone();
        merge_json(&mut cur, patch.get("properties"));
        set_field(member_json, "properties", cur);
    }
    if let Some(gt) = patch.get("gamertag").as_str() {
        set_field(member_json, "gamertag", Json::str(gt));
    }
    if let Some(dt) = patch.get("deviceToken").as_str() {
        set_field(member_json, "deviceToken", Json::str(dt));
    } else if member_json
        .get("deviceToken")
        .as_str()
        .is_none_or(str::is_empty)
    {
        set_field(
            member_json,
            "deviceToken",
            Json::str(peer_device_token(peer)),
        );
    }
    if let Some(nat) = patch.get("nat").as_str() {
        set_field(member_json, "nat", Json::str(nat));
    }
    if xuid != 0 {
        set_field(member_json, "xuid", Json::str(xuid.to_string()));
        let mut constants = member_json.get("constants").clone();
        let mut sys = constants.get("system").clone();
        if !matches!(sys, Json::Obj(_)) {
            sys = Json::obj(vec![]);
        }
        set_field(&mut sys, "xuid", Json::str(xuid.to_string()));
        if !matches!(constants, Json::Obj(_)) {
            constants = Json::obj(vec![]);
        }
        set_field(&mut constants, "system", sys);
        set_field(member_json, "constants", constants);
    }
}

fn render_member(m: &Member, index: usize, total: usize) -> Json {
    let stored = jattr(&m.attrs, "m");
    let xuid_str = stored
        .get("xuid")
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| super::super::xuid_of(m.id).to_string());
    let gamertag = stored
        .get("gamertag")
        .as_str()
        .unwrap_or_default()
        .to_string();
    let device_token = stored
        .get("deviceToken")
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| peer_device_token(m.id));
    let nat = stored.get("nat").as_str().unwrap_or("open").to_string();
    let active_title_id = stored
        .get("activeTitleId")
        .as_str()
        .map(str::to_string)
        .or_else(|| stored.get("activeTitleId").as_u64().map(|n| n.to_string()))
        .unwrap_or_else(|| {
            super::super::title()
                .map(|t| t.id.to_string())
                .unwrap_or_else(|| "0".into())
        });
    let join_time = stored
        .get("joinTime")
        .as_str()
        .unwrap_or("2026-01-01T00:00:00.000Z")
        .to_string();
    let reserved = stored.get("reserved").as_bool().unwrap_or(false);

    let mut constants = stored.get("constants").clone();
    if !matches!(constants, Json::Obj(_)) {
        constants = Json::obj(vec![
            ("system", Json::obj(vec![])),
            ("custom", Json::obj(vec![])),
        ]);
    }
    let mut c_sys = constants.get("system").clone();
    if !matches!(c_sys, Json::Obj(_)) {
        c_sys = Json::obj(vec![]);
    }
    set_field(&mut c_sys, "xuid", Json::str(xuid_str));
    set_field(&mut c_sys, "index", Json::u64(index as u64));
    if c_sys.get("initialize").is_null() {
        set_field(&mut c_sys, "initialize", Json::Bool(false));
    }
    set_field(&mut constants, "system", c_sys);
    if constants.get("custom").is_null() {
        set_field(&mut constants, "custom", Json::obj(vec![]));
    }

    let mut properties = stored.get("properties").clone();
    if !matches!(properties, Json::Obj(_)) {
        properties = Json::obj(vec![
            (
                "system",
                Json::obj(vec![
                    ("active", Json::Bool(true)),
                    ("ready", Json::Bool(false)),
                ]),
            ),
            ("custom", Json::obj(vec![])),
        ]);
    }
    if properties.get("custom").is_null() {
        set_field(&mut properties, "custom", Json::obj(vec![]));
    }

    let has_next = index + 1 < total;
    let mut fields = Vec::with_capacity(8 + usize::from(has_next));
    fields.push(("constants", constants));
    fields.push(("properties", properties));
    fields.push(("gamertag", Json::str(gamertag)));
    fields.push(("deviceToken", Json::str(device_token)));
    fields.push(("nat", Json::str(nat)));
    fields.push(("activeTitleId", Json::str(active_title_id)));
    fields.push(("joinTime", Json::str(join_time)));
    fields.push(("reserved", Json::Bool(reserved)));
    if has_next {
        fields.push(("next", Json::u64((index + 1) as u64)));
    }
    Json::obj(fields)
}

/// Renders a LAN lobby as an MPSD Contract 107 session JSON object.
pub(crate) fn render_session_body(lobby: &Lobby, change_number: u64) -> Json {
    let m = meta(lobby);
    let branch = m
        .get("branch")
        .as_str()
        .unwrap_or("00000000-0000-0000-0000-000000000000")
        .to_string();
    let correlation_id = m
        .get("correlationId")
        .as_str()
        .unwrap_or("00000000-0000-0000-0000-000000000000")
        .to_string();
    let start_time = m
        .get("startTime")
        .as_str()
        .unwrap_or("2026-01-01T00:00:00.000Z")
        .to_string();
    let constants = if matches!(m.get("constants"), Json::Obj(_)) {
        m.get("constants").clone()
    } else {
        default_constants(lobby.max_members, 0)
    };
    let properties = if matches!(m.get("properties"), Json::Obj(_)) {
        m.get("properties").clone()
    } else {
        default_properties(0)
    };

    let count = lobby.members.len();
    let mut member_entries = Vec::with_capacity(count);
    for (i, mem) in lobby.members.iter().enumerate() {
        member_entries.push((i.to_string(), render_member(mem, i, count)));
    }
    let members_info = Json::obj(vec![
        ("first", Json::u64(0)),
        ("next", Json::u64(count as u64)),
        ("count", Json::u64(count as u64)),
        ("accepted", Json::u64(count as u64)),
    ]);

    Json::obj(vec![
        ("contractVersion", Json::u64(CONTRACT_VERSION)),
        ("correlationId", Json::str(correlation_id)),
        ("branch", Json::str(branch)),
        ("changeNumber", Json::u64(change_number)),
        ("startTime", Json::str(start_time)),
        ("constants", constants),
        ("properties", properties),
        ("membersInfo", members_info),
        ("members", Json::Obj(member_entries)),
    ])
}

pub(super) fn render_summary(lobby: &Lobby) -> Json {
    let m = meta(lobby);
    let scid = text(&m, "scid");
    let template = text(&m, "template");
    let name = text(&m, "name");
    let start_time = m
        .get("startTime")
        .as_str()
        .unwrap_or("2026-01-01T00:00:00.000Z")
        .to_string();
    let visibility = m
        .get("constants")
        .get("system")
        .get("visibility")
        .as_str()
        .unwrap_or("open")
        .to_string();
    let join_restriction = m
        .get("properties")
        .get("system")
        .get("joinRestriction")
        .as_str()
        .unwrap_or("none")
        .to_string();
    let keywords = m.get("properties").get("system").get("keywords").clone();
    let keywords = if matches!(keywords, Json::Arr(_)) {
        keywords
    } else {
        Json::Arr(Vec::new())
    };
    let first_xuid = lobby
        .members
        .first()
        .map(|mem| {
            jattr(&mem.attrs, "m")
                .get("xuid")
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| super::super::xuid_of(mem.id).to_string())
        })
        .unwrap_or_default();

    let has_first_xuid = !first_xuid.is_empty();
    let mut fields = Vec::with_capacity(8 + usize::from(has_first_xuid));
    fields.push((
        "sessionRef",
        Json::obj(vec![
            ("scid", Json::str(scid)),
            ("templateName", Json::str(template)),
            ("name", Json::str(name)),
        ]),
    ));
    fields.push(("startTime", Json::str(start_time)));
    fields.push(("visibility", Json::str(visibility)));
    fields.push(("joinRestriction", Json::str(join_restriction)));
    fields.push(("keywords", keywords));
    fields.push(("status", Json::str("active")));
    fields.push(("accepted", Json::u64(lobby.members.len() as u64)));
    fields.push(("maxMembersCount", Json::u64(u64::from(lobby.max_members))));
    if has_first_xuid {
        fields.push(("firstMemberXuid", Json::str(first_xuid)));
    }
    Json::obj(fields)
}
