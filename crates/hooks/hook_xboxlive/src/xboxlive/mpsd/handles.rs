//! MPSD handle storage, lobby attachment, and query endpoints.

use std::collections::VecDeque;

use peerparty_core::{Lobby, set_attr};

use super::crud::search_scid;
use super::types::{StoredHandle, attr_json, jattr, meta, session_id, set_field, text};
use crate::log;
use crate::net;
use crate::util::json::Json;

fn collect_handles(lobby: &Lobby) -> Vec<Json> {
    let mut out = Vec::new();
    for h in jattr(&lobby.attrs, "handles").as_arr() {
        out.push(h.clone());
    }
    for mem in &lobby.members {
        for h in jattr(&mem.attrs, "h").as_arr() {
            out.push(h.clone());
        }
    }
    out
}

const MAX_HANDLES_PER_LIST: usize = 64;

pub(super) fn upsert_handle_in_list(list: &mut VecDeque<Json>, handle_json: &Json) {
    if handle_json
        .get("type")
        .as_str()
        .is_some_and(|t| t.eq_ignore_ascii_case("activity"))
        && let Some(owner) = handle_json.get("ownerXuid").as_str()
    {
        list.retain(|h| {
            !(h.get("type")
                .as_str()
                .is_some_and(|t| t.eq_ignore_ascii_case("activity"))
                && h.get("ownerXuid").as_str() == Some(owner))
        });
    } else if let Some(id) = handle_json.get("id").as_str() {
        list.retain(|h| {
            !h.get("id")
                .as_str()
                .is_some_and(|existing| existing.eq_ignore_ascii_case(id))
        });
    }
    while list.len() >= MAX_HANDLES_PER_LIST {
        list.pop_front();
    }
    list.push_back(handle_json.clone());
}

/// Error returned when syncing MPSD handle lists with the LAN lobby.
#[derive(Debug, Clone)]
enum HandleSyncError {
    /// Updating the backing LAN lobby or member attributes failed.
    LanUpdate(String),
}

impl std::fmt::Display for HandleSyncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::LanUpdate(detail) => write!(f, "{detail}"),
        }
    }
}

impl std::error::Error for HandleSyncError {}

fn update_handle_list(
    lobby_id: &str,
    update_both: bool,
    mut f: impl FnMut(&mut VecDeque<Json>) -> bool,
) -> Result<(), HandleSyncError> {
    let Some(lan) = net::lan() else {
        return Ok(());
    };
    let Some(mut lobby) = lan.lobby(lobby_id) else {
        return Ok(());
    };
    let is_owner = lobby.owner == lan.me();
    if is_owner {
        let mut list = VecDeque::from(jattr(&lobby.attrs, "handles").as_arr().to_vec());
        if f(&mut list) {
            set_attr(
                &mut lobby.attrs,
                attr_json("handles", &Json::Arr(Vec::from(list)), true),
            );
            if let Err(e) = lan.update(lobby_id, Some(&lobby), &[], &[]) {
                log!("xboxlive mpsd: handle list lan.update failed for {lobby_id}: {e:?}");
                return Err(HandleSyncError::LanUpdate(format!("{e:?}")));
            }
        }
    }
    if (update_both || !is_owner)
        && let Some(me) = lobby.member(lan.me())
    {
        let mut list = VecDeque::from(jattr(&me.attrs, "h").as_arr().to_vec());
        if f(&mut list)
            && let Err(e) = lan.update(
                lobby_id,
                None,
                &[attr_json("h", &Json::Arr(Vec::from(list)), true)],
                &[],
            )
        {
            log!("xboxlive mpsd: member handle lan.update failed for {lobby_id}: {e:?}");
            return Err(HandleSyncError::LanUpdate(format!("{e:?}")));
        }
    }
    Ok(())
}

fn attach_handle_to_lobby(lobby_id: &str, handle_json: &Json) -> Result<(), HandleSyncError> {
    update_handle_list(lobby_id, false, |list| {
        upsert_handle_in_list(list, handle_json);
        true
    })
}

pub(super) fn detach_handle_from_lobby(lobby_id: &str, handle_id: &str) {
    if let Err(e) = update_handle_list(lobby_id, true, |list| {
        let before = list.len();
        list.retain(|h| {
            !h.get("id")
                .as_str()
                .is_some_and(|id| id.eq_ignore_ascii_case(handle_id))
        });
        list.len() != before
    }) {
        log!("xboxlive mpsd: detach_handle_from_lobby({lobby_id}, {handle_id}) failed: {e}");
    }
}

pub(super) fn post_handle(body: &Json) -> (u16, String) {
    let Some(lan) = net::lan() else {
        return (503, String::new());
    };
    let kind = body
        .get("type")
        .as_str()
        .unwrap_or("activity")
        .to_ascii_lowercase();
    let sref = body.get("sessionRef");
    let scid = text(sref, "scid");
    let template = text(sref, "templateName");
    let name = text(sref, "name");
    if scid.is_empty() || template.is_empty() || name.is_empty() {
        return (400, String::new());
    }
    let id = crate::util::encoding::uuid();
    let owner_xuid = super::super::xuid_of(lan.me());
    let mut handle_fields = vec![
        ("id", Json::str(id.clone())),
        ("type", Json::str(kind.clone())),
        ("version", Json::u64(1)),
        (
            "sessionRef",
            Json::obj(vec![
                ("scid", Json::str(scid.clone())),
                ("templateName", Json::str(template.clone())),
                ("name", Json::str(name.clone())),
            ]),
        ),
        ("ownerXuid", Json::str(owner_xuid.to_string())),
    ];
    if !body.get("searchAttributes").is_null() {
        handle_fields.push(("searchAttributes", body.get("searchAttributes").clone()));
    }
    if !body.get("inviteAttributes").is_null() {
        handle_fields.push(("inviteAttributes", body.get("inviteAttributes").clone()));
    }
    if let Some(invited) = body.get("invitedXuid").as_str() {
        handle_fields.push(("invitedXuid", Json::str(invited)));
    }
    let handle_json = Json::obj(handle_fields);

    let lobby_id = session_id(&scid, &template, &name);
    super::super::state().mpsd.put_handle(StoredHandle {
        id: id.clone(),
        scid: scid.clone(),
        template: template.clone(),
        name: name.clone(),
    });
    if let Err(e) = attach_handle_to_lobby(&lobby_id, &handle_json) {
        log!("xboxlive mpsd: post_handle failed to attach {id} to {lobby_id}: {e}");
        let _ = super::super::state().mpsd.remove_handle(&id);
        return (500, String::new());
    }

    if kind == "invite"
        && let Some(invited_xuid) = body
            .get("invitedXuid")
            .as_str()
            .and_then(super::super::mpa::parse_user_id)
            .or_else(|| body.get("invitedXuid").as_u64())
        && let Some(peer) = super::super::peer_of(invited_xuid)
    {
        let connect = format!("xbl-handle:{id}");
        let sent = crate::invite::send(Some(peer), &connect);
        log!("xboxlive mpsd: invite handle {id} to xuid {invited_xuid} (sent {sent})");
    } else {
        log!("xboxlive mpsd: created {kind} handle {id} for {lobby_id}");
    }

    (200, Json::obj(vec![("id", Json::str(id))]).to_string())
}

pub(super) fn resolve_handle(handle_id: &str) -> Option<(String, String, String)> {
    if let Some(h) = super::super::state().mpsd.get_handle(handle_id) {
        return Some((h.scid, h.template, h.name));
    }
    for lobby in search_scid(None) {
        for h in collect_handles(&lobby) {
            if h.get("id")
                .as_str()
                .is_some_and(|id| id.eq_ignore_ascii_case(handle_id))
            {
                let sr = h.get("sessionRef");
                return Some((text(sr, "scid"), text(sr, "templateName"), text(sr, "name")));
            }
        }
    }
    None
}

pub(super) fn query_handles(q: &str, body: &Json) -> (u16, String) {
    let want_type = body
        .get("type")
        .as_str()
        .unwrap_or("activity")
        .to_ascii_lowercase();
    let scid = body.get("scid").as_str().filter(|s| !s.is_empty());
    let template = body.get("templateName").as_str().filter(|s| !s.is_empty());
    let include_related = super::super::api::query(q, "include")
        .is_some_and(|v| v.to_ascii_lowercase().contains("relatedinfo"));

    let mut owner_filter: Option<Vec<u64>> = None;
    let owners = body.get("owners");
    if matches!(owners.get("xuids"), Json::Arr(_)) {
        owner_filter = Some(
            owners
                .get("xuids")
                .as_arr()
                .iter()
                .filter_map(|x| {
                    x.as_str()
                        .and_then(super::super::mpa::parse_user_id)
                        .or_else(|| x.as_u64())
                })
                .collect(),
        );
    }

    let lobbies = search_scid(scid);
    let mut results = Vec::new();
    for lobby in &lobbies {
        let m = meta(lobby);
        if let Some(t) = template
            && !text(&m, "template").eq_ignore_ascii_case(t)
        {
            continue;
        }
        for mut h in collect_handles(lobby) {
            if !h
                .get("type")
                .as_str()
                .unwrap_or_default()
                .eq_ignore_ascii_case(&want_type)
            {
                continue;
            }
            if let Some(ref want_owners) = owner_filter {
                let hx = h
                    .get("ownerXuid")
                    .as_str()
                    .and_then(super::super::mpa::parse_user_id)
                    .unwrap_or(0);
                if !want_owners.contains(&hx) {
                    continue;
                }
            }
            if include_related {
                let vis = m
                    .get("constants")
                    .get("system")
                    .get("visibility")
                    .as_str()
                    .unwrap_or("open");
                let jr = m
                    .get("properties")
                    .get("system")
                    .get("joinRestriction")
                    .as_str()
                    .unwrap_or("none");
                let closed = m
                    .get("properties")
                    .get("system")
                    .get("closed")
                    .as_bool()
                    .unwrap_or(false);
                let session_owners = m.get("properties").get("system").get("owners").clone();
                let session_owners = if matches!(session_owners, Json::Arr(_)) {
                    session_owners
                } else {
                    Json::Arr(Vec::new())
                };
                set_field(
                    &mut h,
                    "relatedInfo",
                    Json::obj(vec![
                        ("visibility", Json::str(vis)),
                        ("joinRestriction", Json::str(jr)),
                        ("closed", Json::Bool(closed)),
                        ("maxMembersCount", Json::u64(u64::from(lobby.max_members))),
                        ("membersCount", Json::u64(lobby.members.len() as u64)),
                        ("sessionOwners", session_owners),
                    ]),
                );
            }
            results.push(h);
        }
    }
    (
        200,
        Json::obj(vec![("results", Json::Arr(results))]).to_string(),
    )
}
