use super::*;
use crate::rallyhere::users::player_uuid;
use crate::rallyhere::{Reply, State, World, now_iso};
use crate::util::encoding;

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
            let f = &mut s.overrides[i].1;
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
    if let Err(r) = told(lan, &l.id, Why::Patch, || {
        apply(lan, &l.id, &patched(&l, body))
    }) {
        return r;
    }
    match lan.lobby(&l.id) {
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
    let ids: Vec<String> = mine.iter().map(|(_, id)| id.clone()).collect();
    // The time our list last changed, kept so that an unchanged list keeps its ETag.
    if st.my_sessions.0 != ids || st.my_sessions.1.is_empty() {
        st.my_sessions = (ids, now_iso());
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
            _ => by_type.push((
                kind.clone(),
                Json::obj(vec![
                    ("type", Json::str(&kind)),
                    ("session_ids", Json::Arr(vec![Json::str(id)])),
                ]),
            )),
        }
    }
    by_type
}

// ---- joining ----

/// Results of the LAN's searches and joins, handed from the pump (`on_events`) to the
/// request waiting for them; by our peer id too, since one process may hold two copies.
#[derive(Default)]
pub(super) struct Waits {
    pub(super) searches: HashMap<(PeerId, u64), Vec<Lobby>>,
    pub(super) search_order: std::collections::VecDeque<(PeerId, u64)>,
    pub(super) joins: HashMap<(PeerId, String), JoinResult>,
    pub(super) join_order: std::collections::VecDeque<(PeerId, String)>,
}

impl Waits {
    pub(super) fn record_search(&mut self, key: (PeerId, u64), results: Vec<Lobby>) {
        if self.searches.contains_key(&key) {
            self.search_order.retain(|k| *k != key);
        } else {
            while self.searches.len() >= MAX_WAITS {
                let Some(oldest) = self.search_order.pop_front() else {
                    break;
                };
                self.searches.remove(&oldest);
            }
        }
        self.searches.insert(key, results);
        self.search_order.push_back(key);
    }

    pub(super) fn take_search(&mut self, key: &(PeerId, u64)) -> Option<Vec<Lobby>> {
        let val = self.searches.remove(key)?;
        self.search_order.retain(|k| k != key);
        Some(val)
    }

    pub(super) fn record_join(&mut self, key: (PeerId, String), result: JoinResult) {
        if self.joins.contains_key(&key) {
            self.join_order.retain(|k| k != &key);
        } else {
            while self.joins.len() >= MAX_WAITS {
                let Some(oldest) = self.join_order.pop_front() else {
                    break;
                };
                self.joins.remove(&oldest);
            }
        }
        self.join_order.push_back(key.clone());
        self.joins.insert(key, result);
    }

    pub(super) fn take_join(&mut self, key: &(PeerId, String)) -> Option<JoinResult> {
        let val = self.joins.remove(key)?;
        self.join_order.retain(|k| k != key);
        Some(val)
    }
}

/// More results than requests can be waiting for: older ones are dropped.
pub(super) const MAX_WAITS: usize = 32;

pub(super) static WAITS: LazyLock<(Mutex<Waits>, Condvar)> = LazyLock::new(|| {
    (
        Mutex::new("rallyhere.session.waits", Waits::default()),
        Condvar::new(),
    )
});

/// The joins running, by our peer id and the session.
pub(super) static JOINING: Mutex<Vec<(PeerId, String)>> =
    Mutex::new("rallyhere.session.joining", Vec::new());

/// Forgets a join as running when dropped.
pub(super) struct Joining(pub(super) PeerId, pub(super) String);

impl Drop for Joining {
    fn drop(&mut self) {
        crate::rallyhere::lock_sdk(&JOINING, "rallyhere.session.joining")
            .retain(|(p, i)| !(*p == self.0 && *i == self.1));
    }
}

/// A search on the LAN, waited for until `deadline`; empty when nobody answers.
pub(crate) fn search(lan: &Lan, query: Query, deadline: Instant) -> Vec<Lobby> {
    let key = (lan.me(), lan.search(query));
    let (m, cv) = &*WAITS;
    let mut w = crate::sys::lock(m);
    loop {
        if let Some(r) = w.take_search(&key) {
            return r;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Vec::new();
        }
        w = w.wait_timeout(cv, left);
    }
}

/// The end of a join the LAN is running, waited for until `deadline`.
pub(super) fn wait_join(lan: &Lan, lobby: &str, deadline: Instant) -> JoinResult {
    let key = (lan.me(), lobby.to_string());
    let (m, cv) = &*WAITS;
    let mut w = crate::sys::lock(m);
    loop {
        if let Some(r) = w.take_join(&key) {
            return r;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return JoinResult::TimedOut;
        }
        w = w.wait_timeout(cv, left);
    }
}

/// The leader's copy decides who joins (`Lan::set_join_check`): the session must be
/// joinable, and the team the joiner asks for (its secret, a team id; none is the first)
/// must exist and have room. The LAN refuses a full session itself.
pub(super) fn join_check(l: &Lobby, joiner: PeerId, secret: &str) -> Option<JoinResult> {
    let s = Session::from_lobby(l);
    if !s.joinability.joinable() {
        return Some(JoinResult::NotAllowed);
    }
    let want = match secret.trim() {
        "" => s.teams[0].id,
        t => match t.parse::<i64>() {
            Ok(t) => t,
            Err(_) => return Some(JoinResult::WrongSecret),
        },
    };
    let Some(team) = s.teams.iter().find(|t| t.id == want) else {
        return Some(JoinResult::WrongSecret);
    };
    let on_it = l
        .members
        .iter()
        .take(MAX_PLAYERS)
        .filter(|m| m.id != joiner && s.team_of(&s.fields_of(m)) == team.id)
        .count() as i64;
    (on_it >= team.max_size).then_some(JoinResult::Full)
}

/// The `400` of a join the leader's copy refused (`API §6.3`), or the `404` of one nobody
/// answered.
pub(super) fn join_error(r: JoinResult) -> Reply {
    let (code, desc) = match r {
        JoinResult::Ok => return Reply::empty(200),
        JoinResult::NotFound | JoinResult::TimedOut => return not_found(),
        JoinResult::Full => ("session_full", "Join rejected by host"),
        JoinResult::WrongSecret => ("team_not_found", "Join rejected by host"),
        JoinResult::NotAllowed => ("session_not_joinable", "Join rejected by host"),
    };
    Reply::err(400, code, desc, true)
}

pub(super) fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

/// The session a short code names, by a LAN search on the short code attribute.
pub(super) fn find_by_code(lan: &Lan, code: &str, deadline: Instant) -> Option<Lobby> {
    let mut q = Query::new(NS);
    q.max_results = 8;
    q.filters.push(Filter::Attr {
        key: K_SHORT_CODE.into(),
        op: Op::Eq,
        value: Value::Str(code.into()),
    });
    // What a stranger answers is checked again: only a lobby that really carries the code.
    search(lan, q, deadline).into_iter().take(8).find(|l| {
        l.namespace == NS && code_attr(&l.attrs).is_some_and(|c| c.eq_ignore_ascii_case(code))
    })
}

/// `POST /session/v1/session/{id or short code}/player/me`: we join, as a member of the
/// team asked for (the first by default). The join waits on the LAN (`JOIN_WAIT`) without
/// `state`, which is locked only to read the platform once joined.
pub fn join(world: &World, state: &Mutex<State>, id: &str, body: &Json) -> Reply {
    let Some(lan) = &world.lan else {
        return no_lan();
    };
    if find(lan, id).is_some() {
        return Reply::err(400, "already_in_session", "Already in the session.", true);
    }
    let me = lan.me();
    let requested_team = body.get("team_id").as_i64();
    let secret = requested_team.map_or_else(String::new, |t| t.to_string());
    let deadline = Instant::now() + JOIN_WAIT;
    let key = id.to_ascii_lowercase();
    {
        let mut running = crate::rallyhere::lock_sdk(&JOINING, "rallyhere.session.joining");
        if running.iter().any(|(p, i)| *p == me && *i == key) || running.len() >= MAX_WAITS {
            return Reply::err(
                400,
                "session_join_already_in_progress",
                "Another join of the session is running.",
                true,
            );
        }
        running.push((me, key.clone()));
    }
    let _running = Joining(me, key.clone());
    lan.set_join_check(NS, join_check);
    // By id the LAN asks everyone; by short code a search finds the lobby first.
    let lobby_id = if is_uuid(id) {
        let lid = id.to_ascii_lowercase();
        crate::sys::lock(&WAITS.0).take_join(&(me, lid.clone()));
        match lan.join_by_id_with(NS, &lid, &secret) {
            Ok(()) => lid,
            Err(LobbyError::AlreadyIn) => {
                return Reply::err(
                    400,
                    "session_join_already_in_progress",
                    "Another join of the session is running.",
                    true,
                );
            }
            Err(_) => return not_found(),
        }
    } else {
        let code = id.to_ascii_uppercase();
        if code.len() > MAX_SHORT_CODE || !code.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return not_found();
        }
        let Some(found) = find_by_code(lan, &code, deadline) else {
            return not_found();
        };
        crate::sys::lock(&WAITS.0).take_join(&(me, found.id.clone()));
        match lan.join_with(&found, &secret) {
            Ok(()) => found.id,
            Err(LobbyError::AlreadyIn) => {
                return Reply::err(
                    400,
                    "session_join_already_in_progress",
                    "Another join of the session is running.",
                    true,
                );
            }
            Err(_) => return not_found(),
        }
    };
    let result = wait_join(
        lan,
        &lobby_id,
        deadline.max(Instant::now() + Duration::from_millis(500)),
    );
    if result != JoinResult::Ok {
        // A join nobody answered is dropped, so that a retry starts afresh.
        if matches!(result, JoinResult::TimedOut | JoinResult::NotFound) {
            let _ = lan.leave(&lobby_id);
        }
        return join_error(result);
    }
    let team = requested_team.unwrap_or_else(|| {
        lan.lobby(&lobby_id)
            .map_or(0, |l| Session::from_lobby(&l).teams[0].id)
    });
    let platform = crate::rallyhere::lock_sdk(state, "rallyhere.state").platform_name();
    let mine = PlayerFields {
        team: Some(team),
        status: None,
        version: text_field(body.get("client_version")),
        client_settings: Some(
            client_settings(body.get("client_settings"))
                .unwrap_or_else(|| Json::obj(vec![("platform", Json::str(platform))])),
        ),
        joined: Some(now_iso()),
    };
    let _ = told(lan, &lobby_id, Why::Other, || {
        lan.update(&lobby_id, None, &mine.to_attrs(), &[])
    });
    log!("rallyhere: joined session {lobby_id}");
    Reply::ok(Json::obj(vec![
        ("player_uuid", Json::str(player_uuid(me))),
        ("status", Json::str("member")),
        ("team_id", Json::int(team)),
    ]))
}

// ---- short codes, browser and the small routes ----

/// `POST /session/v1/session/{id}:{action}`: `generate-short-code` is the one action.
pub fn action(world: &World, id_action: &str) -> Reply {
    let (id, name) = id_action.split_once(':').unwrap_or((id_action, ""));
    if name != "generate-short-code" {
        return Reply::err(
            400,
            "session_action_error",
            &format!(
                "Session action \"{}\" not supported.",
                short(name, MAX_TEXT)
            ),
            true,
        );
    }
    let Some(lan) = &world.lan else {
        return no_lan();
    };
    let Some(l) = find(lan, id) else {
        return not_found();
    };
    if l.owner != lan.me() {
        return not_owner();
    }
    // A code no session the LAN shows us already has.
    let mut taken: Vec<String> = lan
        .my_lobbies(NS)
        .iter()
        .filter_map(|l| code_attr(&l.attrs))
        .collect();
    let mut q = Query::new(NS);
    q.max_results = 50;
    taken.extend(
        search(lan, q, Instant::now() + SEARCH_WAIT)
            .iter()
            .take(50)
            .filter_map(|l| code_attr(&l.attrs)),
    );
    let Some(code) = new_code(&taken) else {
        return Reply::err(500, "session_action_error", "No short code was free.", true);
    };
    let mut s = Session::from_lobby(&l);
    s.short_code = Some(code.clone());
    let mut edited = l.clone();
    edited.attrs = s.to_attrs();
    if let Err(r) = told(lan, &l.id, Why::Other, || apply(lan, &l.id, &edited)) {
        return r;
    }
    Reply::ok(Json::obj(vec![("short_code", Json::str(code))]))
}

/// A code of `CODE_LEN` characters of A-Z0-9 that isn't in `taken` (any case).
pub(super) fn new_code(taken: &[String]) -> Option<String> {
    (0..64)
        .map(|_| encoding::random_text(CODE_LEN, CODE_ALPHABET))
        .find(|c| !taken.iter().any(|t| t.eq_ignore_ascii_case(c)))
}

/// `POST|PATCH /session/v1/session/{id}/browser` (the leader): browser info is replaced
/// (POST) or merged into (PATCH).
pub fn browser_set(world: &World, id: &str, body: &Json, merge: bool) -> Reply {
    let Some(lan) = &world.lan else {
        return no_lan();
    };
    let Some(l) = find(lan, id) else {
        return not_found();
    };
    if l.owner != lan.me() {
        return not_owner();
    }
    let mut s = Session::from_lobby(&l);
    let old = s.browser.clone().unwrap_or(Json::Null);
    let mut custom: Vec<(String, Json)> = if merge {
        old.get("custom_data").as_obj().to_vec()
    } else {
        Vec::new()
    };
    for (k, v) in body.get("custom_data").as_obj() {
        match custom.iter_mut().find(|(x, _)| x == k) {
            Some(e) => e.1 = v.clone(),
            None => custom.push((k.clone(), v.clone())),
        }
    }
    let ts = match body.get("created_timestamp") {
        Json::Null
            if merge
                && old
                    .get("created_timestamp")
                    .as_str()
                    .is_some_and(|t| !t.is_empty()) =>
        {
            old.get("created_timestamp").clone()
        }
        Json::Null => Json::str(now_iso()),
        t => t.clone(),
    };
    let browser = bound_browser(&Json::obj(vec![
        ("custom_data", Json::Obj(custom)),
        ("created_timestamp", ts),
    ]));
    s.browser = Some(browser.clone());
    let mut edited = l.clone();
    edited.attrs = s.to_attrs();
    if let Err(r) = told(lan, &l.id, Why::Other, || apply(lan, &l.id, &edited)) {
        return r;
    }
    Reply::ok(browser)
}

/// One session as a browser entry (`API §6.5`), read from its lobby.
pub fn browser_entry(l: &Lobby) -> Json {
    let s = Session::from_lobby(l);
    let custom = s
        .browser
        .as_ref()
        .map(|b| bounded_map(b.get("custom_data")))
        .unwrap_or(Json::Obj(Vec::new()));
    // Members read the instance itself; a stranger, the health the leader publishes.
    let health = s
        .instance
        .as_ref()
        .and_then(|i| i.get("instance_health").as_str())
        .map(|h| short(h, MAX_TEXT))
        .or_else(|| instance_state(&l.attrs).map(|(h, _)| h))
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "unknown".into());
    Json::obj(vec![
        ("session_id", Json::str(short(&l.id, MAX_TEXT))),
        ("instance_health", Json::str(health)),
        (
            "player_count",
            Json::int(l.members.len().min(MAX_PLAYERS) as i64),
        ),
        ("max_player_count", Json::int(i64::from(s.max_members()))),
        ("custom_data", custom),
    ])
}

/// `GET /session/v1/browser?session_type=&region_id=&cursor=&page_size=`: the sessions
/// that have an instance (`API §6.5`) and that we are in or the LAN shows, of the
/// type and region asked for, `page_size` (1..=50, 50 by default) from `cursor`.
pub fn browser(world: &World, query: &[(String, String)]) -> Reply {
    let Some(lan) = &world.lan else {
        return no_lan();
    };
    let get = |k: &str| {
        query
            .iter()
            .find(|(x, _)| x == k)
            .map(|(_, v)| v.as_str())
            .filter(|v| !v.is_empty())
    };
    let (kind, region) = (get("session_type"), get("region_id"));
    let cursor = get("cursor")
        .and_then(|c| c.parse::<usize>().ok())
        .unwrap_or(0);
    let page = get("page_size")
        .and_then(|c| c.parse::<i64>().ok())
        .unwrap_or(50)
        .clamp(1, 50) as usize;
    let mut q = Query::new(NS);
    q.max_results = 50;
    for (key, want) in [(K_TYPE, kind), (K_REGION, region)] {
        if let Some(w) = want {
            q.filters.push(Filter::Attr {
                key: key.into(),
                op: Op::Eq,
                value: Value::Str(w.into()),
            });
        }
    }
    let mut found = lan.my_lobbies(NS);
    for l in search(lan, q, Instant::now() + SEARCH_WAIT)
        .into_iter()
        .take(50)
    {
        if l.namespace == NS && !found.iter().any(|f| f.id == l.id) {
            found.push(l);
        }
    }
    let mut listed: Vec<(String, Json)> = found
        .iter()
        .filter(|l| {
            let s = Session::from_lobby(l);
            // What a stranger answered is checked again against the filters.
            (s.instance.is_some() || instance_state(&l.attrs).is_some())
                && kind.is_none_or(|k| s.kind == k)
                && region.is_none_or(|r| s.region == r)
        })
        .map(|l| (l.id.clone(), browser_entry(l)))
        .collect();
    listed.sort_by(|a, b| a.0.cmp(&b.0));
    let page: Vec<Json> = listed
        .into_iter()
        .skip(cursor)
        .take(page)
        .map(|(_, j)| j)
        .collect();
    Reply::ok(Json::obj(vec![
        ("cursor", Json::int(cursor as i64)),
        ("browser_sessions", Json::Arr(page)),
    ]))
}

/// `GET /session/v1/regions`: the regions harvested from the real service, else the one
/// region, this LAN.
pub fn regions(st: &State) -> Reply {
    let regions = if st.regions.is_empty() {
        vec![Json::obj(vec![
            ("region_id", Json::str(DEFAULT_REGION)),
            ("sort_order", Json::int(1)),
            ("custom_only", Json::Bool(false)),
            ("description", Json::str("PeerParty")),
        ])]
    } else {
        st.regions.clone()
    };
    Reply::ok(Json::obj(vec![
        ("regions", Json::Arr(regions)),
        ("cursor", Json::int(0)),
    ]))
}

/// `GET /session/v2/queues`: there is no matchmaking, so no queue.
pub fn queues(if_none_match: Option<&str>) -> Reply {
    Reply::cached(
        Json::obj(vec![("queues", Json::Arr(Vec::new()))]).to_string(),
        if_none_match,
    )
}

/// `POST /session/v1/audit`: taken and forgotten.
pub fn audit() -> Reply {
    Reply::empty(200)
}

/// `GET /session/v1/instance/health/config` (`API §6.4`).
pub fn health_config() -> Reply {
    Reply::ok(Json::obj(vec![
        ("cadence_seconds", Json::int(10)),
        ("unhealthy_health_check_percentage", Json::Num(0.5)),
        ("missed_checks_before_unknown", Json::int(3)),
    ]))
}
