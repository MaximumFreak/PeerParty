use super::super::*;
use super::join::search;
use super::{apply, find, no_lan, not_found, not_owner};
use crate::rallyhere::{Reply, State, World, now_iso};
use crate::util::encoding;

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
    let mut edited = l;
    edited.attrs = s.to_attrs();
    if let Err(r) = told(lan, &edited.id, Why::Other, || {
        apply(lan, &edited.id, &edited)
    }) {
        return r;
    }
    Reply::ok(Json::obj(vec![("short_code", Json::str(code))]))
}

/// A code of `CODE_LEN` characters of A-Z0-9 that isn't in `taken` (any case).
pub(in crate::rallyhere::session) fn new_code(taken: &[String]) -> Option<String> {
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
    let old = s.browser.take().unwrap_or(Json::Null);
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
    let mut edited = l;
    edited.attrs = s.to_attrs();
    if let Err(r) = told(lan, &edited.id, Why::Other, || {
        apply(lan, &edited.id, &edited)
    }) {
        return r;
    }
    Reply::ok(browser)
}

/// One session as a browser entry (`API §6.5`).
#[cfg(any(test, feature = "test-util"))]
pub fn browser_entry(l: &Lobby) -> Json {
    let s = Session::from_lobby(l);
    browser_entry_from(l, &s)
}

/// One session as a browser entry (`API §6.5`), read from its lobby and parsed session.
fn browser_entry_from(l: &Lobby, s: &Session) -> Json {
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
    let mut listed: Vec<(&Lobby, Session)> = found
        .iter()
        .filter_map(|l| {
            let s = Session::from_lobby(l);
            // What a stranger answered is checked again against the filters.
            ((s.instance.is_some() || instance_state(&l.attrs).is_some())
                && kind.is_none_or(|k| s.kind == k)
                && region.is_none_or(|r| s.region == r))
            .then_some((l, s))
        })
        .collect();
    listed.sort_by(|(a, _), (b, _)| a.id.cmp(&b.id));
    let page: Vec<Json> = listed
        .into_iter()
        .skip(cursor)
        .take(page)
        .map(|(l, s)| browser_entry_from(l, &s))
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
