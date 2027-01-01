use super::super::*;
use super::{find, no_lan, not_found};
use crate::rallyhere::users::player_uuid;
use crate::rallyhere::{Reply, State, World, now_iso};

// ---- joining ----

/// Results of the LAN's searches and joins, handed from the pump (`on_events`) to the
/// request waiting for them; by our peer id too, since one process may hold two copies.
#[derive(Default)]
pub(in crate::rallyhere::session) struct Waits {
    pub(in crate::rallyhere::session) searches: HashMap<(PeerId, u64), Vec<Lobby>>,
    pub(in crate::rallyhere::session) search_order: std::collections::VecDeque<(PeerId, u64)>,
    pub(in crate::rallyhere::session) joins: HashMap<(PeerId, String), JoinResult>,
    pub(in crate::rallyhere::session) join_order: std::collections::VecDeque<(PeerId, String)>,
}

impl Waits {
    pub(in crate::rallyhere::session) fn record_search(
        &mut self,
        key: (PeerId, u64),
        results: Vec<Lobby>,
    ) {
        peerparty_hook_rt::util::baas::bounded_fifo_insert(
            &mut self.searches,
            &mut self.search_order,
            key,
            results,
            MAX_WAITS,
            true,
        );
    }

    pub(in crate::rallyhere::session) fn take_search(
        &mut self,
        key: &(PeerId, u64),
    ) -> Option<Vec<Lobby>> {
        let val = self.searches.remove(key)?;
        self.search_order.retain(|k| k != key);
        Some(val)
    }

    pub(in crate::rallyhere::session) fn record_join(
        &mut self,
        key: (PeerId, String),
        result: JoinResult,
    ) {
        peerparty_hook_rt::util::baas::bounded_fifo_insert(
            &mut self.joins,
            &mut self.join_order,
            key,
            result,
            MAX_WAITS,
            true,
        );
    }

    pub(in crate::rallyhere::session) fn take_join(
        &mut self,
        key: &(PeerId, String),
    ) -> Option<JoinResult> {
        let val = self.joins.remove(key)?;
        self.join_order.retain(|k| k != key);
        Some(val)
    }
}

/// More results than requests can be waiting for: older ones are dropped.
pub(in crate::rallyhere::session) const MAX_WAITS: usize = 32;

pub(in crate::rallyhere::session) static WAITS: LazyLock<(Mutex<Waits>, Condvar)> =
    LazyLock::new(|| {
        (
            Mutex::new("rallyhere.session.waits", Waits::default()),
            Condvar::new(),
        )
    });

/// The joins running, by our peer id and the session.
pub(in crate::rallyhere::session) static JOINING: Mutex<Vec<(PeerId, String)>> =
    Mutex::new("rallyhere.session.joining", Vec::new());

/// Forgets a join as running when dropped.
pub(in crate::rallyhere::session) struct Joining(
    pub(in crate::rallyhere::session) PeerId,
    pub(in crate::rallyhere::session) String,
);

impl Drop for Joining {
    fn drop(&mut self) {
        crate::rallyhere::lock_sdk(&JOINING, "rallyhere.session.joining")
            .retain(|(p, i)| !(*p == self.0 && *i == self.1));
    }
}

/// A search on the LAN, waited for until `deadline`; empty when nobody answers.
pub(crate) fn search(lan: &Lan, query: Query, deadline: Instant) -> Vec<Lobby> {
    let key = (lan.me(), lan.search(query));
    peerparty_hook_rt::util::baas::wait_until(&WAITS, deadline, |w| w.take_search(&key))
        .unwrap_or_default()
}

/// The end of a join the LAN is running, waited for until `deadline`.
pub(in crate::rallyhere::session) fn wait_join(
    lan: &Lan,
    lobby: &str,
    deadline: Instant,
) -> JoinResult {
    let key = (lan.me(), lobby.to_string());
    peerparty_hook_rt::util::baas::wait_until(&WAITS, deadline, |w| w.take_join(&key))
        .unwrap_or(JoinResult::TimedOut)
}

/// The leader's copy decides who joins (`Lan::set_join_check`): the session must be
/// joinable, and the team the joiner asks for (its secret, a team id; none is the first)
/// must exist and have room. The LAN refuses a full session itself.
pub(in crate::rallyhere::session) fn join_check(
    l: &Lobby,
    joiner: PeerId,
    secret: &str,
) -> Option<JoinResult> {
    let s = Session::from_lobby(l);
    if !s.joinability.joinable() {
        return Some(JoinResult::NotAllowed);
    }
    let want = match secret.trim() {
        "" => s.teams.first().map_or(0, |t| t.id),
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
pub(in crate::rallyhere::session) fn join_error(r: JoinResult) -> Reply {
    let (code, desc) = match r {
        JoinResult::Ok => return Reply::empty(200),
        JoinResult::NotFound | JoinResult::TimedOut => return not_found(),
        JoinResult::Full => ("session_full", "Join rejected by host"),
        JoinResult::WrongSecret => ("team_not_found", "Join rejected by host"),
        JoinResult::NotAllowed => ("session_not_joinable", "Join rejected by host"),
    };
    Reply::err(400, code, desc, true)
}

pub(in crate::rallyhere::session) fn is_uuid(s: &str) -> bool {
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
pub(in crate::rallyhere::session) fn find_by_code(
    lan: &Lan,
    code: &str,
    deadline: Instant,
) -> Option<Lobby> {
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
    // `JoinReply` can be processed before the owner's `Msg::State` snapshot arrives.
    // Wait until our own member entry is present in the lobby before reading the session's
    // teams and sending our member attributes; otherwise `lan.update` fails with
    // `LobbyError::NotMember` and drops our player fields silently.
    let state_deadline = deadline.max(Instant::now() + Duration::from_millis(500));
    while !lan.lobby(&lobby_id).is_some_and(|l| l.member(me).is_some()) {
        if Instant::now() >= state_deadline {
            let _ = lan.leave(&lobby_id);
            return join_error(JoinResult::TimedOut);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let team = requested_team.unwrap_or_else(|| {
        lan.lobby(&lobby_id)
            .and_then(|l| Session::from_lobby(&l).teams.first().map(|t| t.id))
            .unwrap_or(0)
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
    if let Err(e) = told(lan, &lobby_id, Why::Other, || {
        lan.update(&lobby_id, None, &mine.to_attrs(), &[])
    }) {
        log!("rallyhere: failed to publish player fields for session {lobby_id}: {e:?}");
    }
    log!("rallyhere: joined session {lobby_id}");
    Reply::ok(Json::obj(vec![
        ("player_uuid", Json::str(player_uuid(me))),
        ("status", Json::str("member")),
        ("team_id", Json::int(team)),
    ]))
}
