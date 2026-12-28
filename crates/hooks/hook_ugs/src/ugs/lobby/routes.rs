use super::*;

/// Lobby's QueryFilter: field, op (CONTAINS, EQ, NE, LT, LE, GT, GE), value.
pub fn passes(view: &Json, filter: &Json) -> bool {
    let field = filter.get("field").as_str().unwrap_or_default();
    let op = filter.get("op").as_str().unwrap_or("EQ");
    let want = text(filter, "value");
    let Some(have) = field_value_ref(view, field).filter(|h| !h.is_null()) else {
        return op.eq_ignore_ascii_case("NE");
    };
    let have_text: std::borrow::Cow<'_, str> = match have {
        Json::Str(s) => std::borrow::Cow::Borrowed(s.as_str()),
        other => std::borrow::Cow::Owned(other.to_string()),
    };
    if op.eq_ignore_ascii_case("CONTAINS") {
        return contains_icase(&have_text, &want);
    }
    use std::cmp::Ordering;
    let ord = if numeric(field) {
        match (have_text.trim().parse::<f64>(), want.trim().parse::<f64>()) {
            (Ok(a), Ok(b)) if a.is_finite() && b.is_finite() => a.partial_cmp(&b),
            _ => None,
        }
    } else if matches!(have, Json::Bool(_)) {
        Some(have_text.as_ref().cmp(&want.to_ascii_lowercase()))
    } else {
        Some(have_text.as_ref().cmp(want.as_str()))
    };
    let eq = |s: &str| op.eq_ignore_ascii_case(s);
    match () {
        _ if eq("EQ") => ord == Some(Ordering::Equal),
        _ if eq("NE") => ord != Some(Ordering::Equal),
        _ if eq("LT") => ord == Some(Ordering::Less),
        _ if eq("LE") => matches!(ord, Some(Ordering::Less | Ordering::Equal)),
        _ if eq("GT") => ord == Some(Ordering::Greater),
        _ if eq("GE") => matches!(ord, Some(Ordering::Greater | Ordering::Equal)),
        _ => false,
    }
}

fn contains_icase(haystack: &str, needle: &str) -> bool {
    if haystack.is_ascii() && needle.is_ascii() {
        let (hb, nb) = (haystack.as_bytes(), needle.as_bytes());
        return nb.is_empty() || hb.windows(nb.len()).any(|w| w.eq_ignore_ascii_case(nb));
    }
    haystack.to_lowercase().contains(&needle.to_lowercase())
}

fn cmp_text_field(a: &Json, b: &Json, key: &str) -> std::cmp::Ordering {
    use std::borrow::Cow;
    fn get_str<'a>(j: &'a Json, key: &str) -> Cow<'a, str> {
        match j.get(key) {
            Json::Str(s) => Cow::Borrowed(s.as_str()),
            Json::Null => Cow::Borrowed(""),
            other => Cow::Owned(other.to_string()),
        }
    }
    get_str(a, key).cmp(&get_str(b, key))
}

fn needs_json_escape(s: &str) -> bool {
    s.bytes().any(|b| b < 0x20 || b == b'"' || b == b'\\')
}

fn cmp_quoted_unescaped(a: &str, b: &str) -> std::cmp::Ordering {
    let (ab, bb) = (a.as_bytes(), b.as_bytes());
    let common = ab.len().min(bb.len());
    match ab[..common].cmp(&bb[..common]) {
        std::cmp::Ordering::Equal => {
            let ca = ab.get(common).copied().unwrap_or(b'"');
            let cb = bb.get(common).copied().unwrap_or(b'"');
            ca.cmp(&cb)
        }
        ord => ord,
    }
}

fn cmp_json_text(x: &Json, y: &Json) -> std::cmp::Ordering {
    match (x, y) {
        (Json::Null, Json::Null) => std::cmp::Ordering::Equal,
        (Json::Bool(a), Json::Bool(b)) => a.cmp(b),
        (Json::Str(a), Json::Str(b)) if !needs_json_escape(a) && !needs_json_escape(b) => {
            cmp_quoted_unescaped(a, b)
        }
        _ => x.to_string().cmp(&y.to_string()),
    }
}

fn sort(views: &mut [Json], order: &[Json]) {
    if order.is_empty() {
        // Oldest first, so every copy lists the LAN's lobbies the same way.
        views.sort_by(|a, b| cmp_text_field(a, b, "created"));
        return;
    }
    views.sort_by(|a, b| {
        for o in order {
            let field = o.get("field").as_str().unwrap_or("Created");
            let asc = !matches!(o.get("asc"), Json::Bool(false));
            let x = field_value_ref(a, field).unwrap_or(&Json::Null);
            let y = field_value_ref(b, field).unwrap_or(&Json::Null);
            let c = if numeric(field) {
                // Indexed numbers are stored as text (`data_entry`), so read them as `passes` does.
                let num = |j: &Json| {
                    j.as_f64()
                        .or_else(|| j.as_str().and_then(|s| s.trim().parse().ok()))
                        .unwrap_or(0.0)
                };
                num(x).total_cmp(&num(y))
            } else {
                cmp_json_text(x, y)
            };
            let c = if asc { c } else { c.reverse() };
            if c != std::cmp::Ordering::Equal {
                return c;
            }
        }
        std::cmp::Ordering::Equal
    });
}

/// A private lobby is left out of every LAN search but one for its id or code (so a
/// modified copy can't list it either); anyone with those may join it, as in UGS.
fn permission(meta: &Json) -> peerparty_core::Permission {
    if flag(meta, "isPrivate") {
        peerparty_core::Permission::Unlisted
    } else {
        peerparty_core::Permission::Public
    }
}

/// Lobbies a query or quick join may return: public and unlocked.
fn listed(l: &Lobby) -> bool {
    let m = meta(l);
    !flag(&m, "isPrivate") && !flag(&m, "isLocked")
}

fn query(body: &Json) -> Reply {
    let Some(lan) = net::lan() else {
        return not_found();
    };
    let count = body.get("count").as_f64().unwrap_or(10.0).clamp(1.0, 100.0) as usize;
    let skip = body.get("skip").as_f64().unwrap_or(0.0).max(0.0) as usize;
    let filters = body.get("filter").as_arr();
    let mut views: Vec<Json> = all_lobbies()
        .iter()
        .filter(|l| listed(l))
        .map(|l| {
            let (v, u) = version_of(&l.id);
            with_version(render(l, lan.me()), v, &u)
        })
        .filter(|v| filters.iter().all(|f| passes(v, f)))
        .collect();
    sort(&mut views, body.get("order").as_arr());
    let results: Vec<Json> = views.into_iter().skip(skip).take(count).collect();
    log!("ugs lobby query: {} found", results.len());
    (
        200,
        Json::obj(vec![
            ("results", Json::Arr(results)),
            ("continuationToken", Json::Null),
        ])
        .to_string(),
    )
}

fn parse_max_players(v: &Json) -> Option<u32> {
    crate::ugs::parse_max_count(v)
}

// ---- create and join ----

fn create(body: &Json, id: Option<&str>) -> Reply {
    let Some(lan) = net::lan() else {
        return not_found();
    };
    let name = body
        .get("name")
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_string();
    if name.is_empty() {
        return err(400, VALIDATION, "Validation Error", "a lobby needs a name");
    }
    let Some(max) = parse_max_players(body.get("maxPlayers")) else {
        return err(
            400,
            VALIDATION,
            "Validation Error",
            "maxPlayers must be an integer from 1 to 100",
        );
    };
    let password = body.get("password").as_str().filter(|p| !p.is_empty());
    if password.is_some_and(|p| p.len() < 8 || p.len() > 64) {
        return err(
            400,
            VALIDATION,
            "Validation Error",
            "a password is 8 to 64 characters",
        );
    }
    if let Some(why) =
        bad_data(body.get("data"), true).or_else(|| bad_data(body.get("player").get("data"), false))
    {
        return bad_request(why);
    }
    let now = now_iso();
    let mut l = Lobby::new(NS);
    l.id = id
        .map(str::to_string)
        .unwrap_or_else(|| random_text(22, ID_ALPHABET));
    l.bucket = random_text(6, CODE_ALPHABET);
    l.max_members = max;
    l.join_by_id = true;
    l.host_migration = true;
    let meta = Json::obj(vec![
        ("name", Json::str(name.clone())),
        ("isPrivate", Json::Bool(flag(body, "isPrivate"))),
        ("isLocked", Json::Bool(flag(body, "isLocked"))),
        ("hasPassword", Json::Bool(password.is_some())),
        ("created", Json::str(now.clone())),
    ]);
    l.permission = permission(&meta);
    l.attrs.push(attr_json("ugs", &meta, true));
    if let Some(p) = password {
        l.attrs.push(password_attr(&l.id, p));
    }
    // A null value is kept (the SDK leaves it out); only a null entry is nothing.
    for (k, v) in pairs(body.get("data")) {
        if !v.is_null() {
            let e = data_entry(v, true);
            let public = e.get("visibility").as_str() == Some("public");
            l.attrs.push(attr_json(&format!("d:{k}"), &e, public));
        }
    }
    l.members = vec![Member {
        id: lan.me(),
        attrs: player_attrs(body.get("player"), &now),
    }];
    check_joins(lan);
    match lan.create_lobby(l) {
        Ok(l) => {
            log!(
                "ugs created lobby {} '{name}' code {} for {}",
                l.id,
                l.bucket,
                l.max_members
            );
            match refresh(&l.id) {
                Some(view) => (201, view.to_string()),
                None => not_found(),
            }
        }
        Err(_) => err(
            409,
            ALREADY_EXISTS,
            "Lobby Already Exists",
            "a lobby with this id exists",
        ),
    }
}

fn join_found(target: Lobby, body: &Json) -> Reply {
    let Some(lan) = net::lan() else {
        return not_found();
    };
    let id = target.id.clone();
    if lan.lobby(&id).is_some() {
        return match refresh(&id) {
            Some(v) => (200, v.to_string()),
            None => not_found(),
        };
    }
    // What the public meta says, to answer at once; the host checks again (`join_check`).
    let m = meta(&target);
    if flag(&m, "isLocked") {
        return err(409, LOCKED, "Lobby Locked", "the lobby is locked");
    }
    if target.open_slots() == 0 {
        return err(409, FULL, "Lobby Full", "the lobby is full");
    }
    let password = body.get("password").as_str().unwrap_or_default();
    if flag(&m, "hasPassword") && password.is_empty() {
        return err(
            403,
            BAD_PASSWORD,
            "Incorrect Password",
            "the lobby needs a password",
        );
    }
    if let Some(why) = bad_data(body.get("player").get("data"), false) {
        return bad_request(why);
    }
    check_joins(lan);
    super::super::clear_join(&id);
    match lan.join_with(&target, password) {
        Ok(()) => {}
        Err(LobbyError::AlreadyIn) => {
            return match refresh(&id) {
                Some(v) => (200, v.to_string()),
                None => not_found(),
            };
        }
        Err(_) => return not_found(),
    }
    match super::super::wait_join(&id, JOIN_WAIT) {
        JoinResult::Ok => {}
        JoinResult::Full => return err(409, FULL, "Lobby Full", "the lobby is full"),
        JoinResult::NotAllowed => return err(409, LOCKED, "Lobby Locked", "the host refused"),
        JoinResult::WrongSecret => {
            return err(
                403,
                BAD_PASSWORD,
                "Incorrect Password",
                "the password is wrong",
            );
        }
        JoinResult::NotFound => return not_found(),
        JoinResult::TimedOut => {
            let _ = lan.leave(&id);
            return err(404, NOT_FOUND, "Lobby Not Found", "the host didn't answer");
        }
    }
    let attrs = player_attrs(body.get("player"), &now_iso());
    let _ = lan.update(&id, None, &attrs, &[]);
    log!("ugs joined lobby {id} '{}'", text(&m, "name"));
    match refresh(&id) {
        Some(v) => (200, v.to_string()),
        None => not_found(),
    }
}

fn quick_join(body: &Json) -> Reply {
    let Some(lan) = net::lan() else {
        return not_found();
    };
    let filters = body.get("filter").as_arr();
    let mut candidates: Vec<(Json, Lobby)> = all_lobbies()
        .into_iter()
        .filter(|l| {
            listed(l)
                && l.open_slots() > 0
                && !flag(&meta(l), "hasPassword")
                && l.member(lan.me()).is_none()
        })
        .map(|l| (with_version(render(&l, lan.me()), 1, &now_iso()), l))
        .filter(|(v, _)| filters.iter().all(|f| passes(v, f)))
        .collect();
    candidates.sort_by_key(|a| text(&a.0, "created"));
    for (_, l) in candidates {
        let r = join_found(l, body);
        if r.0 == 200 {
            return r;
        }
    }
    err(
        404,
        NO_OPEN,
        "No Open Lobbies",
        "no lobby on the LAN matches",
    )
}

fn create_or_join(id: &str, body: &Json) -> Reply {
    match find_by_id(id) {
        Some(l) => join_found(l, body),
        None => create(body, Some(id)),
    }
}

// ---- changes ----

fn update(id: &str, body: &Json) -> Reply {
    let Some(lan) = net::lan() else {
        return not_found();
    };
    let Some(mut l) = lan.lobby(id).filter(|l| l.namespace == NS) else {
        return not_found();
    };
    if !lan.is_owner(id) {
        return err(
            403,
            FORBIDDEN,
            "Forbidden",
            "only the host changes the lobby",
        );
    }
    let mut m = meta(&l);
    if let Some(n) = body.get("name").as_str().filter(|n| !n.trim().is_empty()) {
        set(&mut m, "name", Json::str(n.trim()));
    }
    for k in ["isPrivate", "isLocked"] {
        if let Json::Bool(b) = body.get(k) {
            set(&mut m, k, Json::Bool(*b));
        }
    }
    l.permission = permission(&m);
    if let Some(p) = body.get("password").as_str() {
        if !p.is_empty() && (p.len() < 8 || p.len() > 64) {
            return err(
                400,
                VALIDATION,
                "Validation Error",
                "a password is 8 to 64 characters",
            );
        }
        set(&mut m, "hasPassword", Json::Bool(!p.is_empty()));
        if p.is_empty() {
            remove_attr(&mut l.attrs, PASSWORD_KEY);
        } else {
            set_attr(&mut l.attrs, password_attr(id, p));
        }
    }
    if !body.get("maxPlayers").is_null() {
        let Some(n) = parse_max_players(body.get("maxPlayers")) else {
            return err(
                400,
                VALIDATION,
                "Validation Error",
                "maxPlayers must be an integer from 1 to 100",
            );
        };
        // UpdateRequest: "Must be greater than or equal to the current number of players".
        if (n as usize) < l.members.len() {
            return bad_request(format!(
                "maxPlayers can't be below the {} players in the lobby",
                l.members.len()
            ));
        }
        l.max_members = n;
    }
    if let Some(why) = bad_data(body.get("data"), true) {
        return bad_request(why);
    }
    set_attr(&mut l.attrs, attr_json("ugs", &m, true));
    // A null entry removes its key; a null value (left out by the SDK) is kept as null.
    for (k, v) in pairs(body.get("data")) {
        let key = format!("d:{k}");
        if v.is_null() {
            remove_attr(&mut l.attrs, &key);
        } else {
            let e = data_entry(v, true);
            let public = e.get("visibility").as_str() == Some("public");
            set_attr(&mut l.attrs, attr_json(&key, &e, public));
        }
    }
    let new_host = match body
        .get("hostId")
        .as_str()
        .filter(|h| !h.eq_ignore_ascii_case(&player_id(lan.me())))
    {
        Some(host) => match peer_of(host).filter(|p| l.member(*p).is_some()) {
            Some(peer) => Some((host, peer)),
            None => {
                return err(
                    404,
                    PLAYER_NOT_FOUND,
                    "Player Not Found",
                    "no such player in the lobby",
                );
            }
        },
        None => None,
    };
    if lan.update(id, Some(&l), &[], &[]).is_err() {
        return not_found();
    }
    if let Some((host, peer)) = new_host {
        if lan.promote(id, peer).is_err() {
            return err(
                404,
                PLAYER_NOT_FOUND,
                "Player Not Found",
                "no such player in the lobby",
            );
        }
        log!("ugs lobby {id}: host is now {host}");
    }
    match refresh(id) {
        Some(v) => (200, v.to_string()),
        None => not_found(),
    }
}

fn update_player(id: &str, player: &str, body: &Json) -> Reply {
    let Some(lan) = net::lan() else {
        return not_found();
    };
    let Some(l) = lan.lobby(id).filter(|l| l.namespace == NS) else {
        return not_found();
    };
    if !player.eq_ignore_ascii_case(&player_id(lan.me())) {
        return err(
            403,
            FORBIDDEN,
            "Forbidden",
            "players change only their own data",
        );
    }
    let Some(me) = l.member(lan.me()) else {
        return not_found();
    };
    if let Some(why) = bad_data(body.get("data"), false) {
        return bad_request(why);
    }
    let mut setv = Vec::new();
    let mut remove = Vec::new();
    for (k, v) in pairs(body.get("data")) {
        let key = format!("pd:{k}");
        if v.is_null() {
            remove.push(key);
        } else {
            let e = data_entry(v, false);
            let public = e.get("visibility").as_str() == Some("public");
            setv.push(attr_json(&key, &e, public));
        }
    }
    let mut c = jattr(&me.attrs, "c");
    if c.is_null() {
        c = Json::Obj(vec![]);
    }
    let mut c_changed = false;
    for k in ["connectionInfo", "allocationId"] {
        if let Some(s) = body.get(k).as_str() {
            set(&mut c, k, Json::str(s));
            c_changed = true;
        }
    }
    if c_changed {
        setv.push(attr_json("c", &c, false));
    }
    let mut p = jattr(&me.attrs, "p");
    if p.is_null() {
        p = Json::obj(vec![("joined", Json::str(now_iso()))]);
    }
    set(&mut p, "lastUpdated", Json::str(now_iso()));
    setv.push(attr_json("p", &p, true));
    if lan.update(id, None, &setv, &remove).is_err() {
        return not_found();
    }
    match refresh(id) {
        Some(v) => (200, v.to_string()),
        None => not_found(),
    }
}

fn remove_player(id: &str, player: &str) -> Reply {
    let Some(lan) = net::lan() else {
        return not_found();
    };
    if lan.lobby(id).filter(|l| l.namespace == NS).is_none() {
        return not_found();
    }
    if player.eq_ignore_ascii_case(&player_id(lan.me())) {
        forget(id);
        let _ = lan.leave(id);
        log!("ugs left lobby {id}");
        return (204, String::new());
    }
    if !lan.is_owner(id) {
        return err(
            403,
            FORBIDDEN,
            "Forbidden",
            "only the host removes other players",
        );
    }
    match peer_of(player).map(|p| lan.kick(id, p)) {
        Some(Ok(())) => {
            log!("ugs lobby {id}: removed player {player}");
            refresh(id);
            (204, String::new())
        }
        _ => err(
            404,
            PLAYER_NOT_FOUND,
            "Player Not Found",
            "no such player in the lobby",
        ),
    }
}

fn delete(id: &str) -> Reply {
    let Some(lan) = net::lan() else {
        return not_found();
    };
    if lan.lobby(id).filter(|l| l.namespace == NS).is_none() {
        return not_found();
    }
    if !lan.is_owner(id) {
        return err(
            403,
            FORBIDDEN,
            "Forbidden",
            "only the host deletes the lobby",
        );
    }
    forget(id);
    let _ = lan.destroy(id);
    log!("ugs deleted lobby {id}");
    (204, String::new())
}

fn get(id: &str) -> Reply {
    if let Some(v) = refresh(id) {
        return (200, v.to_string());
    }
    let Some(lan) = net::lan() else {
        return not_found();
    };
    match find_by_id(id) {
        Some(l) => (
            200,
            with_version(render(&l, lan.me()), 1, &now_iso()).to_string(),
        ),
        None => not_found(),
    }
}

fn joined(hosted: bool) -> Reply {
    let Some(lan) = net::lan() else {
        return not_found();
    };
    let ids: Vec<Json> = lan
        .my_lobbies(NS)
        .into_iter()
        .filter(|l| !hosted || l.owner == lan.me())
        .map(|l| Json::str(l.id))
        .collect();
    (200, Json::Arr(ids).to_string())
}

fn tokens(id: &str, body: &Json) -> Reply {
    let Some(lan) = net::lan() else {
        return not_found();
    };
    if lan.lobby(id).filter(|l| l.namespace == NS).is_none() {
        return not_found();
    }
    let wanted: Vec<String> = match body {
        Json::Arr(a) => a
            .iter()
            .filter_map(|t| t.get("tokenType").as_str().map(str::to_string))
            .collect(),
        other => other
            .get("tokenType")
            .as_str()
            .map(|s| vec![s.to_string()])
            .unwrap_or_default(),
    };
    let mut out = Vec::new();
    for t in if wanted.is_empty() {
        vec!["wireJoin".to_string()]
    } else {
        wanted
    } {
        let uri = if t == "vivoxJoin" {
            format!("sip:confctl-g-peerparty.{id}@peerparty.invalid")
        } else {
            channel(id)
        };
        out.push((
            t,
            Json::obj(vec![
                ("tokenValue", Json::str("peerparty")),
                ("uri", Json::str(uri)),
            ]),
        ));
    }
    (200, Json::Obj(out).to_string())
}

fn bulk(id: &str, body: &Json) -> Reply {
    let mut last = get(id);
    if let Json::Obj(_) = body.get("lobbyUpdate") {
        last = update(id, body.get("lobbyUpdate"));
        if last.0 != 200 {
            return last;
        }
    }
    // A refused player update is the answer, as a refused lobby update is: not a 200
    // with the change missing.
    for (player, upd) in pairs(body.get("playerUpdates")) {
        last = update_player(id, player, upd);
        if last.0 / 100 != 2 {
            return last;
        }
    }
    for p in body.get("playersToRemove").as_arr() {
        if let Some(p) = p
            .as_str()
            .map(str::to_string)
            .or_else(|| p.get("id").as_str().map(str::to_string))
        {
            last = remove_player(id, &p);
            if last.0 / 100 != 2 {
                return last;
            }
        }
    }
    if !body.get("playersToAdd").as_arr().is_empty() {
        log!(
            "ugs lobby {id}: bulk update's playersToAdd isn't supported (players join themselves on the LAN)"
        );
    }
    match refresh(id) {
        Some(v) => (200, v.to_string()),
        None => last,
    }
}

fn heartbeat(id: &str) -> Reply {
    match net::lan()
        .and_then(|l| l.lobby(id))
        .filter(|l| l.namespace == NS)
    {
        Some(_) => (204, String::new()),
        None => not_found(),
    }
}

/// Lobby's routes (the SDK's base path ends in /v1).
pub fn handle(method: &str, path: &str, body: &Json) -> Reply {
    let p = path.strip_prefix("/v1").unwrap_or(path);
    let segs: Vec<&str> = p
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    match (method, segs.as_slice()) {
        ("POST", ["create"]) => create(body, None),
        ("POST", ["query"]) => query(body),
        ("POST", ["quickjoin"]) => quick_join(body),
        ("POST", ["joinbycode"]) => {
            let code = body
                .get("lobbyCode")
                .as_str()
                .unwrap_or_default()
                .trim()
                .to_ascii_uppercase();
            if code.is_empty() {
                return err(400, VALIDATION, "Validation Error", "a join code is needed");
            }
            match find_by_code(&code) {
                Some(l) => join_found(l, body),
                None => not_found(),
            }
        }
        ("GET", ["joined"]) => joined(false),
        ("GET", ["hosted"]) => joined(true),
        ("POST", [id, "join"]) => match find_by_id(id) {
            Some(l) => join_found(l, body),
            None => not_found(),
        },
        ("POST", [id, "createorjoin"]) => create_or_join(id, body),
        ("POST", [id, "heartbeat"]) => heartbeat(id),
        ("POST", [id, "reconnect"]) => get(id),
        ("POST", [id, "tokens"]) => tokens(id, body),
        ("POST", [id, "bulkupdate"]) => bulk(id, body),
        ("POST", [id, "players", player]) => update_player(id, player, body),
        ("DELETE", [id, "players", player]) => remove_player(id, player),
        ("GET", [id]) => get(id),
        ("POST", [id]) => update(id, body),
        ("DELETE", [id]) => delete(id),
        _ => err(
            404,
            16404,
            "Not Found",
            "PeerParty doesn't answer this Lobby call",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_max_players_rejects_non_integers_and_non_finite() {
        assert_eq!(parse_max_players(&Json::Num(4.0)), Some(4));
        assert_eq!(parse_max_players(&Json::Num(1.0)), Some(1));
        assert_eq!(parse_max_players(&Json::Num(100.0)), Some(100));
        assert_eq!(parse_max_players(&Json::Num(0.0)), None);
        assert_eq!(parse_max_players(&Json::Num(101.0)), None);
        assert_eq!(parse_max_players(&Json::Num(4.5)), None);
        assert_eq!(parse_max_players(&Json::Num(f64::NAN)), None);
        assert_eq!(parse_max_players(&Json::Num(f64::INFINITY)), None);
        assert_eq!(parse_max_players(&Json::Num(f64::NEG_INFINITY)), None);
    }

    fn reference_sort(views: &mut [Json], order: &[Json]) {
        if order.is_empty() {
            views.sort_by_key(|a| text(a, "created"));
            return;
        }
        views.sort_by(|a, b| {
            for o in order {
                let field = o.get("field").as_str().unwrap_or("Created");
                let asc = !matches!(o.get("asc"), Json::Bool(false));
                let (x, y) = (
                    field_value(a, field).unwrap_or(Json::Null),
                    field_value(b, field).unwrap_or(Json::Null),
                );
                let c = if numeric(field) {
                    let num = |j: &Json| {
                        j.as_f64()
                            .or_else(|| j.as_str().and_then(|s| s.trim().parse().ok()))
                            .unwrap_or(0.0)
                    };
                    num(&x).total_cmp(&num(&y))
                } else {
                    x.to_string().cmp(&y.to_string())
                };
                let c = if asc { c } else { c.reverse() };
                if c != std::cmp::Ordering::Equal {
                    return c;
                }
            }
            std::cmp::Ordering::Equal
        });
    }

    fn view_ids(views: &[Json]) -> Vec<&str> {
        views
            .iter()
            .map(|v| v.get("id").as_str().unwrap_or_default())
            .collect()
    }

    fn make_view(id: &str, created: Option<Json>, fields: Vec<(&str, Json)>) -> Json {
        let mut obj = vec![("id", Json::str(id))];
        if let Some(c) = created {
            obj.push(("created", c));
        }
        obj.extend(fields);
        Json::obj(obj)
    }

    fn order_spec(field: &str, asc: bool) -> Json {
        Json::obj(vec![("field", Json::str(field)), ("asc", Json::Bool(asc))])
    }

    #[test]
    fn sort_matches_reference_default_created_order() {
        let base = vec![
            make_view("s2", Some(Json::str("2026-01-02T00:00:00Z")), vec![]),
            make_view("missing", None, vec![]),
            make_view("s1", Some(Json::str("2026-01-01T00:00:00Z")), vec![]),
            make_view("null", Some(Json::Null), vec![]),
            make_view("num", Some(Json::Num(42.0)), vec![]),
            make_view("bool", Some(Json::Bool(true)), vec![]),
            make_view("arr", Some(Json::Arr(vec![Json::Num(1.0)])), vec![]),
            make_view("obj", Some(Json::obj(vec![("k", Json::Num(1.0))])), vec![]),
        ];
        let mut got = base.clone();
        let mut expected = base;
        sort(&mut got, &[]);
        reference_sort(&mut expected, &[]);
        assert_eq!(view_ids(&got), view_ids(&expected));
    }

    #[test]
    fn sort_matches_reference_custom_single_multi_and_mixed_types() {
        let indexed_num = |val: Json| {
            Json::obj(vec![(
                "score",
                Json::obj(vec![
                    ("index", Json::str("N1")),
                    ("visibility", Json::str("public")),
                    ("value", val),
                ]),
            )])
        };
        let base = vec![
            make_view(
                "a",
                Some(Json::str("t2")),
                vec![
                    ("name", Json::str("alpha")),
                    ("maxPlayers", Json::Num(4.0)),
                    ("isLocked", Json::Bool(true)),
                    ("data", indexed_num(Json::str("10"))),
                ],
            ),
            make_view(
                "b",
                Some(Json::str("t1")),
                vec![
                    ("name", Json::str("a\"b")),
                    ("maxPlayers", Json::Num(2.0)),
                    ("isLocked", Json::Bool(false)),
                    ("data", indexed_num(Json::str("2"))),
                ],
            ),
            make_view(
                "c",
                Some(Json::str("t3")),
                vec![
                    ("name", Json::str("a\\b")),
                    ("maxPlayers", Json::Num(4.0)),
                    ("isLocked", Json::Null),
                    ("data", indexed_num(Json::Num(7.5))),
                ],
            ),
            make_view(
                "d",
                Some(Json::str("t1")),
                vec![
                    ("name", Json::Bool(false)),
                    ("data", indexed_num(Json::str("not-a-num"))),
                ],
            ),
            make_view(
                "e",
                Some(Json::str("t2")),
                vec![("name", Json::Arr(vec![Json::Num(1.0)]))],
            ),
            make_view(
                "f",
                Some(Json::str("t2")),
                vec![("name", Json::obj(vec![("x", Json::Num(1.0))]))],
            ),
            make_view("g", None, vec![("isLocked", Json::Bool(false))]),
            make_view(
                "h",
                Some(Json::str("t1")),
                vec![
                    ("name", Json::Num(99.0)),
                    ("maxPlayers", Json::Num(10.0)),
                    ("isLocked", Json::Bool(true)),
                ],
            ),
            make_view(
                "p1",
                Some(Json::str("t1")),
                vec![("name", Json::str("lobby"))],
            ),
            make_view(
                "p2",
                Some(Json::str("t1")),
                vec![("name", Json::str("lobby 2"))],
            ),
            make_view("p3", Some(Json::str("t1")), vec![("name", Json::str(""))]),
            make_view("p4", Some(Json::str("t1")), vec![("name", Json::str(" "))]),
            make_view("p5", Some(Json::str("t1")), vec![("name", Json::str("a"))]),
            make_view("p6", Some(Json::str("t1")), vec![("name", Json::str("a!"))]),
        ];

        let orders = [
            vec![order_spec("Name", true)],
            vec![order_spec("Name", false)],
            vec![order_spec("MaxPlayers", true), order_spec("Created", false)],
            vec![order_spec("MaxPlayers", false), order_spec("Name", true)],
            vec![order_spec("IsLocked", true), order_spec("ID", false)],
            vec![order_spec("IsLocked", false), order_spec("ID", true)],
            vec![order_spec("N1", true), order_spec("ID", true)],
            vec![order_spec("N1", false), order_spec("ID", true)],
            vec![
                order_spec("MissingField", true),
                order_spec("Created", true),
            ],
        ];
        for order in orders {
            let mut got = base.clone();
            let mut expected = base.clone();
            sort(&mut got, &order);
            reference_sort(&mut expected, &order);
            assert_eq!(view_ids(&got), view_ids(&expected), "order={order:?}");
        }
    }

    #[test]
    fn contains_icase_matches_ascii_and_unicode() {
        assert!(contains_icase("Hello World", ""));
        assert!(contains_icase("Hello World", "wOrLd"));
        assert!(!contains_icase("Hi", "longer"));
        assert!(contains_icase("Café", "cafÉ"));
        assert!(!contains_icase("Café", "tee"));
    }

    #[test]
    fn passes_matches_ops_case_insensitively() {
        let v = make_view("p1", None, vec![("name", Json::str("Alpha"))]);
        let f = |k: &str, o: &str, s: &str| {
            Json::obj(vec![
                ("field", Json::str(k)),
                ("op", Json::str(o)),
                ("value", Json::str(s)),
            ])
        };
        assert!(passes(&v, &f("Name", "eq", "Alpha")));
        assert!(passes(&v, &f("Name", "contains", "lph")));
        assert!(passes(&v, &f("Missing", "ne", "x")));
        assert!(!passes(&v, &f("Missing", "eq", "x")));
    }
}
