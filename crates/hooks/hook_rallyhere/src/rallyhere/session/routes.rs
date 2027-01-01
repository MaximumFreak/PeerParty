use super::*;
use crate::rallyhere::users::player_uuid;
use crate::rallyhere::{Reply, State, World, now_iso};
use crate::util::encoding;

mod browser;
mod join;

#[cfg(any(test, feature = "test-util"))]
pub use browser::browser_entry;
#[cfg(test)]
pub(super) use browser::new_code;
pub use browser::{action, audit, browser, browser_set, health_config, queues, regions};
pub use join::join;
pub(crate) use join::search;
#[cfg(test)]
pub(super) use join::{JOINING, MAX_WAITS, WAITS, Waits, is_uuid, join_check, join_error};
#[cfg(not(test))]
pub(super) use join::{WAITS, join_check};

// ---- requests ----

pub(crate) fn not_found() -> Reply {
    Reply::err(404, "session_not_found", "Session not found.", true)
}

pub(crate) fn not_owner() -> Reply {
    Reply::err(
        404,
        "not_owner",
        "Only the session's leader may do this.",
        true,
    )
}

pub(crate) fn no_lan() -> Reply {
    Reply::err(
        503,
        "service_unavailable",
        "PeerParty's LAN isn't running",
        true,
    )
}

/// The session a path names by id or short code, among those this copy is in.
pub(crate) fn find(lan: &Lan, id: &str) -> Option<Lobby> {
    let mine = lan.my_lobbies(NS);
    let by_id = mine.iter().position(|l| l.id.eq_ignore_ascii_case(id));
    let i = by_id.or_else(|| {
        mine.iter()
            .position(|l| code_attr(&l.attrs).is_some_and(|c| c.eq_ignore_ascii_case(id)))
    })?;
    mine.into_iter().nth(i)
}

/// The template of a session type: by its key, or else by its `session_type`.
pub(super) fn template<'a>(st: &'a State, kind: &str) -> Option<&'a Json> {
    st.templates
        .iter()
        .find(|(k, _)| k == kind)
        .or_else(|| {
            st.templates
                .iter()
                .find(|(_, t)| t.get("session_type").as_str() == Some(kind))
        })
        .map(|(_, t)| t)
}

/// `GET /session/v1/template`: the config's templates, each with its `session_type`.
pub fn templates(st: &State, if_none_match: Option<&str>) -> Reply {
    let all = st
        .templates
        .iter()
        .map(|(k, t)| {
            let mut t = t.clone();
            if let Json::Obj(p) = &mut t
                && !p.iter().any(|(f, _)| f == "session_type")
            {
                p.insert(0, ("session_type".into(), Json::str(k)));
            }
            (k.clone(), t)
        })
        .collect();
    Reply::cached(
        Json::obj(vec![("templates", Json::Obj(all))]).to_string(),
        if_none_match,
    )
}

/// `POST /session/v1/session`: a new session of a type the config has a template for,
/// led by us. A player already in a session of that type gets that one. `state` is read
/// first and let go: creating the lobby doesn't hold it.
pub fn create(world: &World, state: &Mutex<State>, body: &Json) -> Reply {
    let kind = body.get("session_type").as_str().unwrap_or_default();
    let (template, platform) = {
        let st = crate::rallyhere::lock_sdk(state, "rallyhere.state");
        (template(&st, kind).cloned(), st.platform_name())
    };
    let Some(t) = template else {
        crate::log::gap(
            "rallyhere",
            &format!(
                "session template \"{}\" isn't in the title's data (config\\session\\template.json or its harvested copy) (404)",
                short(kind, MAX_TEXT)
            ),
        );
        return Reply::err(
            404,
            "session_template_not_found",
            "Session template not found.",
            true,
        );
    };
    let Some(lan) = &world.lan else {
        return no_lan();
    };
    lan.set_join_check(NS, join_check);
    if let Some(l) = lan
        .my_lobbies(NS)
        .into_iter()
        .find(|l| text_attr(&l.attrs, K_TYPE).as_deref() == Some(kind))
    {
        return Reply::ok(Json::obj(vec![("session_id", Json::str(l.id))]));
    }
    let num_teams = t
        .get("num_teams")
        .as_i64()
        .filter(|n| *n > 0)
        .unwrap_or(1)
        .min(MAX_TEAMS);
    let per_team = t
        .get("players_per_team")
        .as_i64()
        .filter(|n| *n > 0)
        .unwrap_or(DEFAULT_TEAM_SIZE)
        .min(MAX_TEAM_SIZE);
    let now = now_iso();
    let session = Session {
        kind: kind.to_string(),
        region: text_field(body.get("region_id"))
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| DEFAULT_REGION.into()),
        created: now.clone(),
        // Open as the template says; LAN players are the player's friends.
        joinability: Joinability {
            open: t.get("default_public").as_bool().unwrap_or(false),
            friends: true,
            platform: false,
        },
        teams: (0..num_teams)
            .map(|id| Team {
                id,
                max_size: per_team,
            })
            .collect(),
        browser: None,
        instance: None,
        platform_session: None,
        short_code: None,
        overrides: Vec::new(),
    };
    let settings = client_settings(body.get("client_settings"))
        .unwrap_or_else(|| Json::obj(vec![("platform", Json::str(platform))]));
    let mine = PlayerFields {
        team: Some(0),
        status: None,
        version: text_field(body.get("client_version")),
        client_settings: Some(settings),
        joined: Some(now),
    };
    let mut l = Lobby::new(NS);
    l.id = encoding::uuid();
    l.max_members = session.max_members();
    l.permission = session.joinability.permission();
    l.join_by_id = true;
    l.host_migration = true;
    l.attrs = session.to_attrs();
    l.members = vec![Member {
        id: lan.me(),
        attrs: mine.to_attrs(),
    }];
    let id = l.id.clone();
    match told(lan, &id, Why::Create, || lan.create_lobby(l)) {
        Ok(l) => {
            log!(
                "rallyhere: created session {} ({kind}, {} players at most)",
                l.id,
                l.max_members
            );
            Reply::ok(Json::obj(vec![("session_id", Json::str(l.id))]))
        }
        Err(e) => Reply::err(500, "session_create_failed", &format!("{e:?}"), true),
    }
}

/// `GET /session/v1/session/{id or short code}`.
pub fn get(world: &World, id: &str, if_none_match: Option<&str>) -> Reply {
    let Some(lan) = &world.lan else {
        return no_lan();
    };
    match find(lan, id) {
        Some(l) => Reply::cached(render_for(lan, &l).to_string(), if_none_match),
        None => not_found(),
    }
}

/// The lobby with a PATCH (`API §6.2`) merged in: region, joinability, teams by
/// `team_id`, players by uuid (members only). A password is ignored.
pub fn patched(l: &Lobby, body: &Json) -> Lobby {
    let mut s = Session::from_lobby(l);
    if let Some(r) = text_field(body.get("region_id")).filter(|r| !r.is_empty()) {
        s.region = r;
    }
    // `joinable: false` closes the session; `true` opens it to friends when it was closed.
    match body.get("joinable").as_bool() {
        Some(false) => s.joinability = Joinability::default(),
        Some(true) if !s.joinability.joinable() => s.joinability.friends = true,
        _ => {}
    }
    let j = body.get("joinability");
    for (key, flag) in [
        ("open", &mut s.joinability.open),
        ("friends", &mut s.joinability.friends),
        ("platform", &mut s.joinability.platform),
    ] {
        if let Some(b) = j.get(key).as_bool() {
            *flag = b;
        }
    }
    for t in body.get("teams").as_arr().iter().take(MAX_TEAMS as usize) {
        let Some(id) = t.get("team_id").as_i64() else {
            continue;
        };
        if !s.teams.iter().any(|x| x.id == id) {
            if s.teams.len() >= MAX_TEAMS as usize {
                continue;
            }
            s.teams.push(Team {
                id,
                max_size: DEFAULT_TEAM_SIZE,
            });
        }
        if let (Some(n), Some(team)) = (
            t.get("max_size")
                .as_i64()
                .filter(|n| (1..=MAX_TEAM_SIZE).contains(n)),
            s.teams.iter_mut().find(|x| x.id == id),
        ) {
            team.max_size = n;
        }
        for p in t
            .get("players")
            .as_arr()
            .iter()
            .take(MAX_TEAM_SIZE as usize)
        {
            let Some(uuid) = p.get("player_uuid").as_str() else {
                continue;
            };
            let Some(m) = l
                .members
                .iter()
                .find(|m| player_uuid(m.id).eq_ignore_ascii_case(uuid))
            else {
                continue;
            };
            let uuid = player_uuid(m.id);
            let i = match s.overrides.iter().position(|(u, _)| *u == uuid) {
                Some(i) => i,
                None => {
                    s.overrides.push((uuid, PlayerFields::default()));
                    s.overrides.len() - 1
                }
            };
            let Some((_, f)) = s.overrides.get_mut(i) else {
                continue;
            };
            f.team = Some(id);
            if let Some(st) = p
                .get("status")
                .as_str()
                .filter(|v| matches!(*v, "member" | "invited" | "reserved"))
            {
                f.status = Some(st.to_string());
            }
            if let Some(v) = text_field(p.get("version")) {
                f.version = Some(v);
            }
            if let Some(c) = client_settings(p.get("client_settings")) {
                f.client_settings = Some(c);
            }
            if let Some(v) = p.get("joined").as_str() {
                f.joined = Some(short(v, MAX_TEXT));
            }
        }
    }
    let mut out = l.clone();
    pruned(&mut s, l);
    out.max_members = s.max_members();
    out.permission = s.joinability.permission();
    out.attrs = s.to_attrs();
    out
}

/// Forgets what the leader set for players who are no longer members.
pub(super) fn pruned(s: &mut Session, l: &Lobby) {
    s.overrides
        .retain(|(u, _)| l.members.iter().any(|m| player_uuid(m.id) == *u));
}

/// Sets a lobby we lead to `edited`. The LAN ignores an edit when the lobby is no longer
/// ours (a host migration got there first), so ownership is checked after the update:
/// then the answer is `not_owner`, not a 200 for a change that wasn't made.
pub(crate) fn apply(lan: &Lan, id: &str, edited: &Lobby) -> Result<(), Reply> {
    if lan.update(id, Some(edited), &[], &[]).is_err() {
        return Err(not_found());
    }
    if !lan.is_owner(id) {
        return Err(not_owner());
    }
    Ok(())
}

/// `PATCH /session/v1/session/{id}` (the leader only).
pub fn patch(world: &World, id: &str, body: &Json) -> Reply {
    let Some(lan) = &world.lan else {
        return no_lan();
    };
    let Some(l) = find(lan, id) else {
        return not_found();
    };
    if l.owner != lan.me() {
        return not_owner();
    }
    let after = match told(lan, &l.id, Why::Patch, || {
        apply(lan, &l.id, &patched(&l, body))?;
        Ok(lan.lobby(&l.id))
    }) {
        Ok(after) => after,
        Err(r) => return r,
    };
    match after {
        Some(l) => Reply::cached(render_for(lan, &l).to_string(), None),
        None => not_found(),
    }
}

/// `DELETE /session/v1/session/{id}/player/me`: we leave; a leader hands the session on.
pub fn leave(world: &World, id: &str) -> Reply {
    let Some(lan) = &world.lan else {
        return no_lan();
    };
    let Some(l) = find(lan, id) else {
        return not_found();
    };
    match told(lan, &l.id, Why::Leave, || lan.leave(&l.id)) {
        Ok(()) => {
            log!("rallyhere: left session {}", l.id);
            Reply::empty(204)
        }
        Err(_) => not_found(),
    }
}

/// `DELETE /session/v1/session/{id}/player/uuid/{uuid}`: our own uuid leaves; the leader
/// removes another player.
pub fn kick(world: &World, id: &str, uuid: &str) -> Reply {
    let Some(lan) = &world.lan else {
        return no_lan();
    };
    if uuid.eq_ignore_ascii_case(&player_uuid(lan.me())) {
        return leave(world, id);
    }
    let Some(l) = find(lan, id) else {
        return not_found();
    };
    if l.owner != lan.me() {
        return not_owner();
    }
    let Some(target) = l
        .members
        .iter()
        .map(|m| m.id)
        .find(|p| player_uuid(*p).eq_ignore_ascii_case(uuid))
    else {
        return Reply::err(
            404,
            "session_player_not_found",
            "No such player in the session.",
            true,
        );
    };
    let kicked = told(lan, &l.id, Why::Other, || {
        lan.kick(&l.id, target)?;
        if let Some(mut after) = lan.lobby(&l.id) {
            let mut s = Session::from_lobby(&after);
            let before = s.overrides.len();
            pruned(&mut s, &after);
            if s.overrides.len() != before {
                after.attrs = s.to_attrs();
                let _ = lan.update(&l.id, Some(&after), &[], &[]);
            }
        }
        Ok::<(), LobbyError>(())
    });
    if kicked.is_err() {
        return not_found();
    }
    log!("rallyhere: removed {uuid} from session {}", l.id);
    Reply::empty(204)
}

/// `GET /session/v1/player/me/session`: the sessions we are in, by type; `{}` in none.
pub fn my_sessions(world: &World, st: &mut State, if_none_match: Option<&str>) -> Reply {
    let Some(lan) = &world.lan else {
        return no_lan();
    };
    let mut mine: Vec<(String, String)> = lan
        .my_lobbies(NS)
        .iter()
        .map(|l| {
            (
                text_attr(&l.attrs, K_TYPE).unwrap_or_default(),
                l.id.clone(),
            )
        })
        .collect();
    mine.sort();
    // The time our list last changed, kept so that an unchanged list keeps its ETag.
    let unchanged = st.my_sessions.0.len() == mine.len()
        && st.my_sessions.0.iter().zip(&mine).all(|(a, (_, b))| a == b);
    if !unchanged || st.my_sessions.1.is_empty() {
        st.my_sessions = (mine.iter().map(|(_, id)| id.clone()).collect(), now_iso());
    }
    if mine.is_empty() {
        return Reply::cached("{}".into(), if_none_match);
    }
    let body = Json::obj(vec![
        ("sessions", Json::Obj(group_by_type(mine))),
        ("last_updated_timestamp", Json::str(&st.my_sessions.1)),
    ]);
    Reply::cached(body.to_string(), if_none_match)
}

/// `(type, id)` pairs as `type -> {type, session_ids}`, in the order the types first appear.
pub(super) fn group_by_type(sessions: Vec<(String, String)>) -> Vec<(String, Json)> {
    let mut by_type: Vec<(String, Json)> = Vec::new();
    for (kind, id) in sessions {
        match by_type.iter_mut().find(|(k, _)| *k == kind) {
            Some((_, Json::Obj(o))) => {
                if let Some((_, Json::Arr(ids))) = o.iter_mut().find(|(k, _)| k == "session_ids") {
                    ids.push(Json::str(id));
                }
            }
            _ => {
                let obj = Json::obj(vec![
                    ("type", Json::str(&kind)),
                    ("session_ids", Json::Arr(vec![Json::str(id)])),
                ]);
                by_type.push((kind, obj));
            }
        }
    }
    by_type
}
